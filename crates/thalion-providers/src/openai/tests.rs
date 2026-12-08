use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use thalion_core::prompt::layout::assert_cache_prefix_stable;
use thalion_core::provider::{
    ChatRequest, ModelCapabilities, Provider, ProviderError, SelfCheckItem, SelfCheckKind,
    StopReason, StreamEvent, ToolCall, ToolSpec, Usage,
};
use thalion_core::session::{Message, Part, Role};
use wiremock::matchers::{bearer_token, method, path};
use wiremock::{Mock, MockServer as WiremockMockServer, ResponseTemplate};

use self::server::{MockServer, RecordedRequest};
use super::{
    CredentialError, ErrorResponse, KeySource, OpenAiCompatibleConfig, OpenAiCompatibleProvider,
    ProviderInitError, ProviderResponse, SecretKey, map_http_error,
};

mod server;

const TEST_KEY: &str = "sk-test-T03";
const LONG_CONTEXT_MARKER: &str = "THALION-LONG-CONTEXT-MARKER-7F3A";

#[test]
fn outbound_credential_headers_are_sensitive_in_request_debug() {
    let transport = super::ReqwestTransport::new(reqwest::Client::new());
    let request = super::HttpRequest::post(
        "http://127.0.0.1/v1/messages".parse().unwrap(),
        vec![
            ("X-Api-Key".into(), TEST_KEY.into()),
            ("Authorization".into(), format!("Bearer {TEST_KEY}")),
        ],
        Vec::new(),
    );
    let built = transport.prepare(request).build().unwrap();
    for name in ["authorization", "x-api-key"] {
        assert!(
            built.headers()[name].is_sensitive(),
            "{name} must be redacted"
        );
    }
    assert!(!format!("{built:?}").contains(TEST_KEY));
}

struct StaticKeySource {
    key: SecretKey,
    loads: AtomicUsize,
}

impl StaticKeySource {
    fn new(key: &str) -> Self {
        Self {
            key: SecretKey::new(key),
            loads: AtomicUsize::new(0),
        }
    }

    fn loads(&self) -> usize {
        self.loads.load(Ordering::SeqCst)
    }
}

impl KeySource for StaticKeySource {
    fn load(&self, _service: &str, _account: &str) -> Result<SecretKey, CredentialError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        Ok(self.key.clone())
    }
}

fn config(base_url: impl Into<String>, timeout: Duration) -> OpenAiCompatibleConfig {
    let mut config = OpenAiCompatibleConfig::new(base_url, "thalion-tests", "M0-T03");
    config.timeout = timeout;
    config
}

fn provider(server: &MockServer, key: &str, timeout: Duration) -> OpenAiCompatibleProvider {
    let source = StaticKeySource::new(key);
    OpenAiCompatibleProvider::connect_with_source_and_transport(
        config(server.uri(), timeout),
        &source,
        server.transport(),
    )
    .expect("provider should connect with a fake key")
}

fn sse(body: impl Into<String>) -> ProviderResponse {
    ProviderResponse::mock_sse(body)
}

fn data(value: Value) -> String {
    format!("data: {value}\n\n")
}

fn done() -> &'static str {
    "data: [DONE]\n\n"
}

async fn collect(
    stream: BoxStream<'static, Result<StreamEvent, ProviderError>>,
) -> Vec<Result<StreamEvent, ProviderError>> {
    stream.collect().await
}

fn chat_request(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.to_owned(),
        system: "You are a test assistant.".to_owned(),
        messages: vec![Message {
            role: Role::User,
            parts: vec![Part::Text("hello".to_owned())],
            interrupted: false,
        }],
        tools: Vec::new(),
        max_output: 256,
        cache_key: Some("session-1".to_owned()),
    }
}

#[tokio::test]
async fn key_is_loaded_from_source_and_used_without_leaking_in_debug() {
    let server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock_json(
            200,
            json!({"data": [{"id": "gpt-4o-mini"}]}),
        ))
    });

    let source = StaticKeySource::new(TEST_KEY);
    let provider = OpenAiCompatibleProvider::connect_with_source_and_transport(
        config(server.uri(), Duration::from_secs(5)),
        &source,
        server.transport(),
    )
    .expect("provider should connect");

    let models = provider
        .test_connection()
        .await
        .expect("connection should succeed");
    assert_eq!(models.len(), 1);
    assert_eq!(source.loads(), 1);

    let requests = server.requests();
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/v1/models");
    let authorization = requests[0]
        .header("authorization")
        .expect("authorization header");
    assert!(authorization.starts_with("Bearer "));

    let debug = format!("{provider:?}");
    assert!(
        !debug.contains(TEST_KEY),
        "provider debug output leaked the key"
    );
    let config_debug = format!("{:?}", config(server.uri(), Duration::from_secs(5)));
    assert!(
        !config_debug.contains(TEST_KEY),
        "config debug output leaked the key"
    );
}

#[tokio::test]
async fn empty_key_from_source_is_rejected() {
    let source = StaticKeySource::new("");
    let result = OpenAiCompatibleProvider::connect_with_source(
        config("http://127.0.0.1:1", Duration::from_secs(1)),
        &source,
    );
    assert!(matches!(result, Err(ProviderInitError::EmptyKey)));
}

#[tokio::test]
async fn test_connection_sorts_mainstream_models_and_filters_non_chat_models() {
    let server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock_json(
            200,
            json!({
                "data": [
                    {"id": "text-embedding-3-small"},
                    {"id": "custom-model", "context_window": 32000},
                    {"id": "deepseek-chat"},
                    {"id": "gpt-4o-mini"}
                ]
            }),
        ))
    });

    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    let models = provider
        .test_connection()
        .await
        .expect("connection should succeed");
    let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, vec!["gpt-4o-mini", "deepseek-chat", "custom-model"]);
    assert_eq!(models[2].context_window, Some(32_000));
}

#[tokio::test]
async fn test_connection_caps_model_list_timeout_at_ten_seconds() {
    let server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock_json(
            200,
            json!({"data": [{"id": "gpt-4o-mini"}]}),
        ))
    });
    let provider = provider(&server, TEST_KEY, Duration::from_secs(30));

    provider
        .test_connection()
        .await
        .expect("connection should succeed");

    assert_eq!(server.requests()[0].timeout, Some(Duration::from_secs(10)));
}

#[tokio::test]
async fn test_connection_limits_models_to_eight_after_ranking() {
    let server = MockServer::start(|_request| {
        let models: Vec<Value> = (0..12)
            .map(|index| json!({"id": format!("custom-model-{index}")}))
            .collect();
        Ok(ProviderResponse::mock_json(200, json!({"data": models})))
    });

    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    let models = provider
        .test_connection()
        .await
        .expect("model list should succeed");

    assert_eq!(models.len(), 8);
}

#[tokio::test]
async fn reqwest_transport_fetches_models_with_bearer_key() {
    let server = WiremockMockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(bearer_token(TEST_KEY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": "gpt-4o-mini"}]
        })))
        .mount(&server)
        .await;

    let source = StaticKeySource::new(TEST_KEY);
    let provider = OpenAiCompatibleProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &source,
    )
    .expect("provider should connect to a valid relay URL");
    let models = provider
        .test_connection()
        .await
        .expect("the mock relay should accept the bearer key");

    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "gpt-4o-mini");
}

#[tokio::test]
async fn invalid_key_maps_to_invalid_key() {
    let server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock_json(
            401,
            json!({"error": {"message": "invalid api key"}}),
        ))
    });

    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    assert_eq!(
        provider.test_connection().await.expect_err("must fail"),
        ProviderError::InvalidKey
    );
}

#[tokio::test]
async fn insufficient_balance_maps_from_402_and_quota_429() {
    let server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock_json(
            402,
            json!({"error": {"message": "payment required"}}),
        ))
    });
    let first = provider(&server, TEST_KEY, Duration::from_secs(5));
    assert_eq!(
        first.test_connection().await.expect_err("must fail"),
        ProviderError::InsufficientBalance
    );

    let server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock_json(
            429,
            json!({"error": {"message": "insufficient quota"}}),
        ))
    });
    let second = provider(&server, TEST_KEY, Duration::from_secs(5));
    assert_eq!(
        second.test_connection().await.expect_err("must fail"),
        ProviderError::InsufficientBalance
    );
}

#[tokio::test]
async fn rate_limit_maps_to_rate_limited() {
    let server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock_json(
            429,
            json!({"error": {"message": "too many requests"}}),
        ))
    });
    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    assert_eq!(
        provider.test_connection().await.expect_err("must fail"),
        ProviderError::RateLimited
    );
}

#[test]
fn context_length_errors_map_to_context_overflow() {
    let body = br#"{"error":{"code":"context_length_exceeded","type":"invalid_request_error","message":"This model's maximum context length is 128000 tokens"}}"#;
    let parsed = ErrorResponse::parse(body, "", false);
    assert_eq!(map_http_error(400, &parsed), ProviderError::ContextOverflow);
}

#[tokio::test]
async fn timeout_maps_to_timeout() {
    let server = MockServer::start(|_request| Err(ProviderError::Timeout));

    let provider = provider(&server, TEST_KEY, Duration::from_millis(100));
    assert_eq!(
        provider.test_connection().await.expect_err("must fail"),
        ProviderError::Timeout
    );
}

#[tokio::test]
async fn reqwest_timeout_maps_to_timeout_without_retrying() {
    let server = WiremockMockServer::start().await;
    let delayed_models = Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(250)))
        .expect(1);
    delayed_models.mount(&server).await;

    let source = StaticKeySource::new(TEST_KEY);
    let provider = OpenAiCompatibleProvider::connect_with_source(
        config(server.uri(), Duration::from_millis(25)),
        &source,
    )
    .expect("provider should connect to the mock relay");

    assert_eq!(
        provider
            .test_connection()
            .await
            .expect_err("request must time out"),
        ProviderError::Timeout
    );
    server.verify().await;
}

#[tokio::test]
async fn address_errors_map_to_bad_url() {
    let server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock(
            404,
            "text/plain",
            b"not found".to_vec(),
        ))
    });
    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    assert_eq!(
        provider.test_connection().await.expect_err("must fail"),
        ProviderError::BadUrl
    );

    let source = StaticKeySource::new(TEST_KEY);
    let result = OpenAiCompatibleProvider::connect_with_source(
        config("not-a-url", Duration::from_secs(1)),
        &source,
    );
    assert!(matches!(result, Err(ProviderInitError::BadUrl)));
}

#[tokio::test]
async fn malformed_provider_responses_return_generic_errors() {
    let server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock(
            200,
            "application/json",
            b"malformed-model-list-sentinel".to_vec(),
        ))
    });
    let model_provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    let model_error = model_provider
        .test_connection()
        .await
        .expect_err("malformed model list must fail");
    assert!(matches!(
        &model_error,
        ProviderError::Network(detail) if !detail.contains("malformed-model-list-sentinel")
    ));

    let completion_server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock(
            200,
            "application/json",
            b"malformed-completion-sentinel".to_vec(),
        ))
    });
    let completion_provider = provider(&completion_server, TEST_KEY, Duration::from_secs(5));
    let completion_result = completion_provider
        .stream(chat_request("gpt-4o-mini"))
        .await;
    assert!(matches!(
        &completion_result,
        Err(ProviderError::Network(detail)) if !detail.contains("malformed-completion-sentinel")
    ));

    let stream_server =
        MockServer::start(|_request| Ok(sse("data: malformed-stream-sentinel\n\n")));
    let stream_provider = provider(&stream_server, TEST_KEY, Duration::from_secs(5));
    let stream_events = collect(
        stream_provider
            .stream(chat_request("gpt-4o-mini"))
            .await
            .expect("stream request should start"),
    )
    .await;
    assert!(matches!(
        stream_events.as_slice(),
        [Err(ProviderError::Network(detail))]
            if !detail.contains("malformed-stream-sentinel")
    ));
}

#[tokio::test]
async fn stream_parses_text_usage_and_request_shape() {
    let server = MockServer::start(|_request| {
        let mut body = String::new();
        body.push_str(&data(json!({"choices": [{"delta": {"content": "Hel"}}]})));
        body.push_str(&data(json!({"choices": [{"delta": {"content": "lo"}}]})));
        body.push_str(&data(
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
        ));
        body.push_str(&data(json!({
            "choices": [],
            "usage": {
                "prompt_tokens": 10,
                "prompt_tokens_details": {"cached_tokens": 4},
                "completion_tokens": 3,
                "completion_tokens_details": {"reasoning_tokens": 1}
            }
        })));
        body.push_str(done());
        Ok(sse(body))
    });

    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    let mut request = chat_request("gpt-4o-mini");
    request.tools = vec![
        ToolSpec {
            name: "z_tool".to_owned(),
            description: "last".to_owned(),
            schema: json!({"type": "object"}),
        },
        ToolSpec {
            name: "a_tool".to_owned(),
            description: "first".to_owned(),
            schema: json!({"type": "object"}),
        },
    ];

    let events = collect(provider.stream(request).await.expect("stream should start")).await;
    assert_eq!(
        events,
        vec![
            Ok(StreamEvent::TextDelta("Hel".to_owned())),
            Ok(StreamEvent::TextDelta("lo".to_owned())),
            Ok(StreamEvent::Usage(Usage {
                input: Some(10),
                cached_input: Some(4),
                cache_write_input: None,
                output: Some(3),
                reasoning_output: Some(1),
                total: None,
            })),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ]
    );

    let requests = server.requests();
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/v1/chat/completions");
    let request: Value = serde_json::from_slice(&requests[0].body).expect("request JSON");
    assert_eq!(request["model"], "gpt-4o-mini");
    assert_eq!(request["stream"], true);
    assert_eq!(request["stream_options"]["include_usage"], true);
    assert_eq!(request["max_tokens"], 256);
    assert_eq!(request["prompt_cache_key"], "session-1");
    assert_eq!(request["messages"][0]["role"], "system");
    assert_eq!(
        request["messages"][0]["content"],
        "You are a test assistant."
    );
    assert_eq!(request["messages"][1]["role"], "user");
    assert_eq!(request["messages"][1]["content"], "hello");
    assert_eq!(request["tools"][0]["function"]["name"], "a_tool");
    assert_eq!(request["tools"][1]["function"]["name"], "z_tool");
    assert_eq!(request["tool_choice"], "auto");
}

#[tokio::test]
async fn cache_prefix_is_stable_and_prompt_cache_key_is_the_session() {
    let server = MockServer::start(|_request| {
        let mut body = String::new();
        body.push_str(&data(json!({"choices": [{"delta": {"content": "ok"}}]})));
        body.push_str(&data(
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
        ));
        body.push_str(done());
        Ok(sse(body))
    });
    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    let mut first = chat_request("gpt-4o-mini");
    first.tools = vec![
        ToolSpec {
            name: "z_tool".to_owned(),
            description: "last".to_owned(),
            schema: json!({"type": "object"}),
        },
        ToolSpec {
            name: "a_tool".to_owned(),
            description: "first".to_owned(),
            schema: json!({"type": "object"}),
        },
    ];
    let mut second = first.clone();
    second.messages.push(Message {
        role: Role::Assistant,
        parts: vec![Part::Text("ok".to_owned())],
        interrupted: false,
    });
    second.messages.push(Message {
        role: Role::User,
        parts: vec![Part::Text("next".to_owned())],
        interrupted: false,
    });

    collect(
        provider
            .stream(first.clone())
            .await
            .expect("first stream starts"),
    )
    .await;
    collect(
        provider
            .stream(second.clone())
            .await
            .expect("second stream starts"),
    )
    .await;
    assert_cache_prefix_stable(&first, &second);

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let first_body: Value = serde_json::from_slice(&requests[0].body).expect("first body");
    let second_body: Value = serde_json::from_slice(&requests[1].body).expect("second body");
    assert_eq!(first_body["prompt_cache_key"], "session-1");
    assert_eq!(second_body["prompt_cache_key"], "session-1");
    assert_eq!(first_body["tools"][0]["function"]["name"], "a_tool");
    assert_eq!(first_body["tools"][1]["function"]["name"], "z_tool");
}

#[tokio::test]
async fn request_serializes_assistant_tool_calls_and_tool_results() {
    let server = MockServer::start(|_request| {
        let mut body = String::new();
        body.push_str(&data(json!({"choices": [{"delta": {"content": "ok"}}]})));
        body.push_str(&data(
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
        ));
        body.push_str(done());
        Ok(sse(body))
    });
    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    let mut request = chat_request("gpt-4o-mini");
    request.messages = vec![
        Message {
            role: Role::User,
            parts: vec![Part::Text("read the file".to_owned())],
            interrupted: false,
        },
        Message {
            role: Role::Assistant,
            parts: vec![
                Part::Text("reading".to_owned()),
                Part::ToolCall(ToolCall {
                    id: "call_1".to_owned(),
                    name: "read_file".to_owned(),
                    args: json!({"path": "a.txt"}),
                    provider_state: None,
                }),
            ],
            interrupted: false,
        },
        Message {
            role: Role::Tool,
            parts: vec![Part::ToolResult {
                tool_call_id: "call_1".to_owned(),
                content: "file contents".to_owned(),
                is_error: false,
            }],
            interrupted: false,
        },
    ];
    let _ = collect(provider.stream(request).await.expect("stream should start")).await;

    let body = server.requests()[0].body_json();
    assert_eq!(body["messages"][1]["role"], "user");
    assert_eq!(body["messages"][2]["role"], "assistant");
    assert_eq!(body["messages"][2]["content"], "reading");
    assert_eq!(body["messages"][2]["tool_calls"][0]["id"], "call_1");
    assert_eq!(
        body["messages"][2]["tool_calls"][0]["function"]["name"],
        "read_file"
    );
    assert_eq!(
        body["messages"][2]["tool_calls"][0]["function"]["arguments"],
        "{\"path\":\"a.txt\"}"
    );
    assert_eq!(body["messages"][3]["role"], "tool");
    assert_eq!(body["messages"][3]["tool_call_id"], "call_1");
    assert_eq!(body["messages"][3]["content"], "file contents");
}

#[tokio::test]
async fn stream_assembles_multiple_tool_calls_by_index() {
    let server = MockServer::start(|_request| {
        let mut body = String::new();
        body.push_str(&data(json!({
            "choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "call_a", "type": "function", "function": {"name": "echo", "arguments": "{\"text\":"}},
                {"index": 1, "id": "call_b", "type": "function", "function": {"name": "echo", "arguments": "{\"text\":"}}
            ]}}]
        })));
        body.push_str(&data(json!({
            "choices": [{"delta": {"tool_calls": [
                {"index": 0, "function": {"arguments": "\"first\"}"}},
                {"index": 1, "function": {"arguments": "\"second\"}"}}
            ]}}]
        })));
        body.push_str(&data(
            json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
        ));
        body.push_str(&data(json!({
            "choices": [],
            "usage": {"prompt_tokens": 7, "completion_tokens": 2}
        })));
        body.push_str(done());
        Ok(sse(body))
    });

    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    let request = chat_request("gpt-4o-mini");
    let events = collect(provider.stream(request).await.expect("stream should start")).await;

    assert_eq!(
        events,
        vec![
            Ok(StreamEvent::ToolCall(thalion_core::provider::ToolCall {
                id: "call_a".to_owned(),
                name: "echo".to_owned(),
                args: json!({"text": "first"}),
                provider_state: None,
            })),
            Ok(StreamEvent::ToolCall(thalion_core::provider::ToolCall {
                id: "call_b".to_owned(),
                name: "echo".to_owned(),
                args: json!({"text": "second"}),
                provider_state: None,
            })),
            Ok(StreamEvent::Usage(Usage {
                input: Some(7),
                cached_input: None,
                cache_write_input: None,
                output: Some(2),
                reasoning_output: None,
                total: None,
            })),
            Ok(StreamEvent::Done(StopReason::ToolUse)),
        ]
    );
}

#[tokio::test]
async fn stream_appends_repeated_tool_name_delta_fragments() {
    let server = MockServer::start(|_request| {
        let mut body = String::new();
        body.push_str(&data(json!({
            "choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "call_repeated", "type": "function", "function": {"name": "x", "arguments": "{}"}}
            ]}}]
        })));
        body.push_str(&data(json!({
            "choices": [{"delta": {"tool_calls": [
                {"index": 0, "function": {"name": "x"}}
            ]}}]
        })));
        body.push_str(&data(
            json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
        ));
        body.push_str(done());
        Ok(sse(body))
    });

    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    let events = collect(
        provider
            .stream(chat_request("gpt-4o-mini"))
            .await
            .expect("stream should start"),
    )
    .await;

    assert!(events.contains(&Ok(StreamEvent::ToolCall(ToolCall {
        id: "call_repeated".to_owned(),
        name: "xx".to_owned(),
        args: json!({}),
        provider_state: None,
    }))));
}

#[tokio::test]
async fn non_stream_json_fallback_still_returns_complete_events() {
    let server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock_json(
            200,
            json!({
                "choices": [{
                    "message": {
                        "content": "fallback",
                        "tool_calls": [{
                            "id": "call_json",
                            "type": "function",
                            "function": {"name": "echo", "arguments": "{\"text\":\"json\"}"}
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": {"prompt_tokens": 5, "completion_tokens": 4}
            }),
        ))
    });

    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    let events = collect(
        provider
            .stream(chat_request("gpt-4o-mini"))
            .await
            .expect("stream should start"),
    )
    .await;
    assert_eq!(
        events,
        vec![
            Ok(StreamEvent::TextDelta("fallback".to_owned())),
            Ok(StreamEvent::ToolCall(thalion_core::provider::ToolCall {
                id: "call_json".to_owned(),
                name: "echo".to_owned(),
                args: json!({"text": "json"}),
                provider_state: None,
            })),
            Ok(StreamEvent::Usage(Usage {
                input: Some(5),
                cached_input: None,
                cache_write_input: None,
                output: Some(4),
                reasoning_output: None,
                total: None,
            })),
            Ok(StreamEvent::Done(StopReason::ToolUse)),
        ]
    );
}

#[tokio::test]
async fn self_check_reports_four_passing_items_and_updates_capabilities() {
    let cache_calls = Arc::new(AtomicUsize::new(0));
    let responder = {
        let cache_calls = Arc::clone(&cache_calls);
        move |request: &RecordedRequest| {
            let body = request.body_json();
            let body_text = body.to_string();
            if body_text.contains(LONG_CONTEXT_MARKER) {
                return Ok(ProviderResponse::mock_json(
                    200,
                    json!({
                        "choices": [{
                            "message": {"content": LONG_CONTEXT_MARKER},
                            "finish_reason": "stop"
                        }]
                    }),
                ));
            }
            if body.get("tools").is_some() {
                return Ok(ProviderResponse::mock_json(
                    200,
                    json!({
                        "choices": [{
                            "message": {
                                "tool_calls": [{
                                    "id": "call_self_check",
                                    "type": "function",
                                    "function": {
                                        "name": "echo",
                                        "arguments": "{\"text\":\"thalion-tools-ok\"}"
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }]
                    }),
                ));
            }
            if body_text.contains("Thalion prompt cache prefix") {
                let cached = if cache_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    0
                } else {
                    128
                };
                return Ok(ProviderResponse::mock_json(
                    200,
                    json!({
                        "choices": [{
                            "message": {"content": "OK"},
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": 256,
                            "prompt_tokens_details": {"cached_tokens": cached},
                            "completion_tokens": 1
                        }
                    }),
                ));
            }
            let mut response = String::new();
            response.push_str(&data(json!({"choices": [{"delta": {"content": "one"}}]})));
            response.push_str(&data(json!({"choices": [{"delta": {"content": "two"}}]})));
            response.push_str(&data(
                json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            ));
            response.push_str(done());
            Ok(sse(response))
        }
    };
    let server = MockServer::start(responder);

    let provider = provider(&server, TEST_KEY, Duration::from_secs(10));
    let report = provider.run_self_check("gpt-4o-mini").await;
    let kinds: Vec<SelfCheckKind> = report.items.iter().map(|item| item.kind).collect();
    assert_eq!(
        kinds,
        vec![
            SelfCheckKind::Tools,
            SelfCheckKind::Streaming,
            SelfCheckKind::LongContext,
            SelfCheckKind::PromptCache,
        ]
    );
    assert!(report.items.iter().all(|item| item.passed));
    assert!(
        report
            .items
            .iter()
            .all(|item| item.detail_key.ends_with(".passed"))
    );

    let capabilities = provider.capabilities("gpt-4o-mini");
    assert!(capabilities.tools);
    assert!(capabilities.streaming);
    assert!(capabilities.prompt_cache);
    assert_eq!(capabilities.context_window, 128_000);
    assert_eq!(cache_calls.load(Ordering::SeqCst), 2);
    let requests = server.requests();
    assert_eq!(requests[0].body_json()["stream"], false);
    assert!(requests[0].body_json()["tools"].is_array());
    assert_eq!(requests[1].body_json()["stream"], true);
    assert_eq!(requests[2].body_json()["stream"], false);
    assert_eq!(requests[3].body_json()["stream"], false);
    assert!(requests[3].body_json()["prompt_cache_key"].is_string());
    assert_eq!(requests[4].body_json()["stream"], false);
    assert!(requests[4].body_json()["prompt_cache_key"].is_string());
    let long_request = requests
        .iter()
        .find(|request| {
            request
                .body
                .windows(LONG_CONTEXT_MARKER.len())
                .any(|window| window == LONG_CONTEXT_MARKER.as_bytes())
        })
        .expect("long context request should be recorded");
    assert!(long_request.body.len() > 100_000);
}

#[tokio::test]
async fn self_check_failures_degrade_capabilities() {
    let responder = |request: &RecordedRequest| {
        let body = request.body_json();
        let body_text = body.to_string();
        if body_text.contains(LONG_CONTEXT_MARKER) {
            let mut response = String::new();
            response.push_str(&data(json!({"choices": [{"delta": {"content": "wrong"}}]})));
            response.push_str(&data(
                json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            ));
            response.push_str(done());
            return Ok(sse(response));
        }
        if body.get("tools").is_some() {
            let mut response = String::new();
            response.push_str(&data(json!({
                "choices": [{"delta": {"content": "no tool call"}}]
            })));
            response.push_str(&data(
                json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            ));
            response.push_str(done());
            return Ok(sse(response));
        }
        if body_text.contains("Thalion prompt cache prefix") {
            let mut response = String::new();
            response.push_str(&data(json!({"choices": [{"delta": {"content": "OK"}}]})));
            response.push_str(&data(
                json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            ));
            response.push_str(&data(json!({
                "choices": [],
                "usage": {"prompt_tokens": 256, "prompt_tokens_details": {"cached_tokens": 0}, "completion_tokens": 1}
            })));
            response.push_str(done());
            return Ok(sse(response));
        }
        let mut response = String::new();
        response.push_str(&data(
            json!({"choices": [{"delta": {"content": "only one"}}]}),
        ));
        response.push_str(&data(
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
        ));
        response.push_str(done());
        Ok(sse(response))
    };
    let server = MockServer::start(responder);

    let provider = provider(&server, TEST_KEY, Duration::from_secs(10));
    let report = provider.run_self_check("gpt-4o-mini").await;
    assert_eq!(report.items.len(), 4);
    assert!(report.items.iter().all(|item| !item.passed));
    assert!(
        report
            .items
            .iter()
            .all(|item| item.detail_key.ends_with(".failed"))
    );

    let capabilities = provider.capabilities("gpt-4o-mini");
    assert!(!capabilities.tools);
    assert!(!capabilities.streaming);
    assert!(!capabilities.prompt_cache);
    assert_eq!(capabilities.context_window, 32_000);
}

#[tokio::test]
async fn failed_capabilities_disable_features_but_self_checks_can_retry_them() {
    let stream_probe_requests = Arc::new(AtomicUsize::new(0));
    let tool_probe_requests = Arc::new(AtomicUsize::new(0));
    let cache_probe_requests = Arc::new(AtomicUsize::new(0));
    let responder = {
        let stream_probe_requests = Arc::clone(&stream_probe_requests);
        let tool_probe_requests = Arc::clone(&tool_probe_requests);
        let cache_probe_requests = Arc::clone(&cache_probe_requests);
        move |request: &RecordedRequest| {
            let body = request.body_json();
            let body_text = body.to_string();

            if body_text.contains("post-check-probe") {
                if body["stream"] != false {
                    return Ok(ProviderResponse::mock_json(
                        400,
                        json!({"error": {"message": "streaming is not supported"}}),
                    ));
                }
                return Ok(ProviderResponse::mock_json(
                    200,
                    json!({
                        "choices": [{
                            "message": {"content": "fallback response"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 6, "completion_tokens": 2}
                    }),
                ));
            }
            if body_text.contains(LONG_CONTEXT_MARKER) {
                return Ok(ProviderResponse::mock_json(
                    200,
                    json!({
                        "choices": [{
                            "message": {"content": "wrong"},
                            "finish_reason": "stop"
                        }]
                    }),
                ));
            }
            if body_text.contains("Count from one to five.") {
                if body["stream"] != true {
                    return Ok(ProviderResponse::mock_json(
                        400,
                        json!({"error": {"message": "streaming is not supported"}}),
                    ));
                }
                stream_probe_requests.fetch_add(1, Ordering::SeqCst);
                let mut response = String::new();
                response.push_str(&data(json!({"choices": [{"delta": {"content": "one"}}]})));
                response.push_str(&data(
                    json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
                ));
                response.push_str(done());
                return Ok(sse(response));
            }
            if body["tools"].as_array().is_some() {
                tool_probe_requests.fetch_add(1, Ordering::SeqCst);
                return Ok(ProviderResponse::mock_json(
                    200,
                    json!({
                        "choices": [{
                            "message": {"content": "no tool call"},
                            "finish_reason": "stop"
                        }]
                    }),
                ));
            }
            if body_text.contains("Thalion prompt cache prefix") {
                if body["prompt_cache_key"].as_str().is_some() {
                    cache_probe_requests.fetch_add(1, Ordering::SeqCst);
                }
                return Ok(ProviderResponse::mock_json(
                    200,
                    json!({
                        "choices": [{
                            "message": {"content": "OK"},
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": 256,
                            "prompt_tokens_details": {"cached_tokens": 0},
                            "completion_tokens": 1
                        }
                    }),
                ));
            }

            let mut response = String::new();
            response.push_str(&data(json!({"choices": [{"delta": {"content": "one"}}]})));
            response.push_str(&data(
                json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            ));
            response.push_str(done());
            Ok(sse(response))
        }
    };
    let server = MockServer::start(responder);
    let provider = provider(&server, TEST_KEY, Duration::from_secs(10));

    for _ in 0..2 {
        let report = provider.run_self_check("gpt-4o-mini").await;
        assert!(report.items.iter().all(|item| !item.passed));
    }
    assert_eq!(stream_probe_requests.load(Ordering::SeqCst), 2);
    assert_eq!(tool_probe_requests.load(Ordering::SeqCst), 2);
    assert_eq!(cache_probe_requests.load(Ordering::SeqCst), 4);

    let mut request = chat_request("gpt-4o-mini");
    request.messages = vec![Message {
        role: Role::User,
        parts: vec![Part::Text("post-check-probe".to_owned())],
        interrupted: false,
    }];
    request.tools = vec![ToolSpec {
        name: "echo".to_owned(),
        description: "Return the supplied text unchanged.".to_owned(),
        schema: json!({"type": "object"}),
    }];
    let events = collect(
        provider
            .stream(request)
            .await
            .expect("request should start"),
    )
    .await;
    assert_eq!(
        events,
        vec![
            Ok(StreamEvent::TextDelta("fallback response".to_owned())),
            Ok(StreamEvent::Usage(Usage {
                input: Some(6),
                cached_input: None,
                cache_write_input: None,
                output: Some(2),
                reasoning_output: None,
                total: None,
            })),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ]
    );

    let requests = server.requests();
    let follow_up = requests
        .last()
        .expect("follow-up request should be recorded");
    let body = follow_up.body_json();
    assert_eq!(body["stream"], false);
    assert!(body["stream_options"].is_null());
    assert!(body["tools"].is_null());
    assert!(body["prompt_cache_key"].is_null());
}

#[tokio::test]
async fn self_check_rejects_long_context_reply_that_only_contains_marker() {
    let responder = |request: &RecordedRequest| {
        let body = request.body_json();
        let body_text = body.to_string();
        if body_text.contains(LONG_CONTEXT_MARKER) {
            let mut response = String::new();
            response.push_str(&data(json!({
                "choices": [{"delta": {"content": format!("echoed prompt {LONG_CONTEXT_MARKER}")}}]
            })));
            response.push_str(&data(
                json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            ));
            response.push_str(done());
            return Ok(sse(response));
        }
        if body.get("tools").is_some() {
            let mut response = String::new();
            response.push_str(&data(json!({
                "choices": [{"delta": {"tool_calls": [
                    {"index": 0, "id": "call_self_check", "type": "function", "function": {"name": "echo", "arguments": "{\"text\":\"thalion-tools-ok\"}"}}
                ]}}]
            })));
            response.push_str(&data(
                json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
            ));
            response.push_str(done());
            return Ok(sse(response));
        }
        if body_text.contains("Thalion prompt cache prefix") {
            let mut response = String::new();
            response.push_str(&data(json!({"choices": [{"delta": {"content": "OK"}}]})));
            response.push_str(&data(
                json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            ));
            response.push_str(&data(json!({
                "choices": [],
                "usage": {"prompt_tokens": 256, "prompt_tokens_details": {"cached_tokens": 128}, "completion_tokens": 1}
            })));
            response.push_str(done());
            return Ok(sse(response));
        }
        let mut response = String::new();
        response.push_str(&data(json!({"choices": [{"delta": {"content": "one"}}]})));
        response.push_str(&data(json!({"choices": [{"delta": {"content": "two"}}]})));
        response.push_str(&data(
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
        ));
        response.push_str(done());
        Ok(sse(response))
    };
    let server = MockServer::start(responder);

    let provider = provider(&server, TEST_KEY, Duration::from_secs(10));
    let report = provider.run_self_check("gpt-4o-mini").await;
    let long_context = report
        .items
        .iter()
        .find(|item| item.kind == SelfCheckKind::LongContext)
        .expect("long context check should be reported");

    assert!(!long_context.passed);
    assert_eq!(provider.capabilities("gpt-4o-mini").context_window, 32_000);
}

#[test]
fn successful_long_context_recheck_restores_builtin_window() {
    let server =
        MockServer::start(|_request| Ok(ProviderResponse::mock_json(200, json!({"data": []}))));
    let provider = provider(&server, TEST_KEY, Duration::from_secs(1));
    let failed = vec![
        SelfCheckItem {
            kind: SelfCheckKind::Tools,
            passed: true,
            detail_key: "tools.passed".to_owned(),
        },
        SelfCheckItem {
            kind: SelfCheckKind::Streaming,
            passed: true,
            detail_key: "streaming.passed".to_owned(),
        },
        SelfCheckItem {
            kind: SelfCheckKind::LongContext,
            passed: false,
            detail_key: "long_context.failed".to_owned(),
        },
        SelfCheckItem {
            kind: SelfCheckKind::PromptCache,
            passed: true,
            detail_key: "prompt_cache.passed".to_owned(),
        },
    ];
    provider.apply_self_check("gpt-4o-mini", &failed);
    assert_eq!(provider.capabilities("gpt-4o-mini").context_window, 32_000);

    let passed: Vec<SelfCheckItem> = failed
        .into_iter()
        .map(|mut item| {
            item.passed = true;
            item
        })
        .collect();
    provider.apply_self_check("gpt-4o-mini", &passed);

    assert_eq!(provider.capabilities("gpt-4o-mini").context_window, 128_000);
}

#[test]
fn capability_sources_follow_override_then_self_check_then_builtin_then_default() {
    let server =
        MockServer::start(|_request| Ok(ProviderResponse::mock_json(200, json!({"data": []}))));
    let provider = provider(&server, TEST_KEY, Duration::from_secs(1));

    let default = provider.capabilities("unknown-model");
    assert_eq!(default.context_window, 128_000);
    assert_eq!(default.max_output, 4_096);
    assert!(!default.tools);
    assert!(default.streaming);

    let builtin = provider.capabilities("gpt-4o-mini");
    assert_eq!(builtin.context_window, 128_000);
    assert!(builtin.tools);
    assert!(builtin.image_input);

    provider.set_user_override(
        "gpt-4o-mini",
        ModelCapabilities {
            context_window: 9_999,
            max_output: 1_234,
            tools: false,
            streaming: false,
            thinking: false,
            image_input: false,
            pdf_input: false,
            prompt_cache: false,
            price_step: None,
            source: thalion_core::provider::CapabilitySource::Builtin,
        },
    );
    let overridden = provider.capabilities("gpt-4o-mini");
    assert_eq!(overridden.context_window, 9_999);
    assert_eq!(overridden.max_output, 1_234);
    assert_eq!(
        overridden.source,
        thalion_core::provider::CapabilitySource::UserOverride
    );
}

#[tokio::test]
async fn error_details_redact_the_key() {
    let server = MockServer::start(|_request| {
        Ok(ProviderResponse::mock_json(
            500,
            json!({
                "error": {"message": format!("the relay rejected {TEST_KEY}")}
            }),
        ))
    });

    let provider = provider(&server, TEST_KEY, Duration::from_secs(5));
    let error = provider.test_connection().await.expect_err("must fail");
    if let ProviderError::Http(500, detail) = &error {
        assert!(detail.contains("[redacted]"));
        assert!(!detail.contains(TEST_KEY));
    } else {
        assert!(matches!(error, ProviderError::Http(500, _)));
    }
    assert!(
        !format!("{error}").contains(TEST_KEY),
        "display output leaked the key"
    );
    assert!(
        !format!("{error:?}").contains(TEST_KEY),
        "debug output leaked the key"
    );
}

fn override_entry(context_window: u32) -> ModelCapabilities {
    ModelCapabilities {
        context_window,
        max_output: 1_234,
        tools: false,
        streaming: false,
        thinking: false,
        image_input: false,
        pdf_input: false,
        prompt_cache: false,
        price_step: None,
        source: thalion_core::provider::CapabilitySource::Builtin,
    }
}

#[test]
fn the_provider_resolves_built_ins_through_the_shared_table() {
    let server =
        MockServer::start(|_request| Ok(ProviderResponse::mock_json(200, json!({"data": []}))));
    let provider = provider(&server, TEST_KEY, Duration::from_secs(1));

    let shared = crate::registry::builtin(crate::registry::Vendor::OpenAi, "gpt-4o-mini")
        .expect("gpt-4o-mini is in the built-in table");
    assert_eq!(provider.capabilities("gpt-4o-mini"), shared);
}

#[test]
fn the_openai_compatible_provider_uses_cross_vendor_builtin_models() {
    let server =
        MockServer::start(|_request| Ok(ProviderResponse::mock_json(200, json!({"data": []}))));
    let provider = provider(&server, TEST_KEY, Duration::from_secs(1));

    let grok = provider.capabilities("GROK-4.5-fast");
    assert_eq!(
        grok.source,
        thalion_core::provider::CapabilitySource::Builtin
    );
    assert_eq!(grok.context_window, 500_000);
    assert_eq!(grok.price_step, Some(200_000));
}

#[test]
fn openai_compatible_self_check_preserves_cross_vendor_price_step() {
    let server =
        MockServer::start(|_request| Ok(ProviderResponse::mock_json(200, json!({"data": []}))));
    let provider = provider(&server, TEST_KEY, Duration::from_secs(1));

    provider.apply_self_check("grok-4.5", &[]);

    let grok = provider.capabilities("grok-4.5");
    assert_eq!(grok.context_window, 500_000);
    assert_eq!(grok.price_step, Some(200_000));
    assert_eq!(
        grok.source,
        thalion_core::provider::CapabilitySource::SelfCheck
    );
}

#[test]
fn clearing_a_user_override_falls_back_to_the_built_in_entry() {
    let server =
        MockServer::start(|_request| Ok(ProviderResponse::mock_json(200, json!({"data": []}))));
    let provider = provider(&server, TEST_KEY, Duration::from_secs(1));

    provider.set_user_override("gpt-4o-mini", override_entry(9_999));
    assert_eq!(provider.capabilities("gpt-4o-mini").context_window, 9_999);

    assert!(provider.clear_user_override("gpt-4o-mini"));
    let after_clearing = provider.capabilities("gpt-4o-mini");
    assert_eq!(
        after_clearing.source,
        thalion_core::provider::CapabilitySource::Builtin
    );
    assert_ne!(after_clearing.context_window, 9_999);
    assert!(!provider.clear_user_override("gpt-4o-mini"));
}

#[test]
fn capability_state_is_not_shared_between_endpoints() {
    let relay =
        || MockServer::start(|_request| Ok(ProviderResponse::mock_json(200, json!({"data": []}))));
    let first = provider(&relay(), TEST_KEY, Duration::from_secs(1));
    let second = provider(&relay(), TEST_KEY, Duration::from_secs(1));

    first.set_user_override("gpt-4o-mini", override_entry(9_999));
    assert_eq!(first.capabilities("gpt-4o-mini").context_window, 9_999);
    assert_eq!(
        second.capabilities("gpt-4o-mini").source,
        thalion_core::provider::CapabilitySource::Builtin
    );

    let failed = vec![
        SelfCheckItem {
            kind: SelfCheckKind::Tools,
            passed: false,
            detail_key: "tools.failed".to_owned(),
        },
        SelfCheckItem {
            kind: SelfCheckKind::Streaming,
            passed: false,
            detail_key: "streaming.failed".to_owned(),
        },
        SelfCheckItem {
            kind: SelfCheckKind::LongContext,
            passed: false,
            detail_key: "long_context.failed".to_owned(),
        },
        SelfCheckItem {
            kind: SelfCheckKind::PromptCache,
            passed: false,
            detail_key: "prompt_cache.failed".to_owned(),
        },
    ];
    first.apply_self_check("gpt-5", &failed);
    assert!(!first.capabilities("gpt-5").tools);
    assert!(second.capabilities("gpt-5").tools);
    assert_eq!(
        second.capabilities("gpt-5").source,
        thalion_core::provider::CapabilitySource::Builtin
    );
}
#[test]
fn retry_after_parses_seconds_dates_and_oversized_valid_numbers() {
    use super::retry_after;
    use time::macros::datetime;

    let received = datetime!(2026-12-07 10:00:00 UTC);
    for (header, seconds) in [
        (" 30 ", Some(30)),
        ("31", Some(31)),
        ("Mon, 07 Dec 2026 10:00:30 GMT", Some(30)),
        ("Monday, 07-Dec-26 10:00:31 GMT", Some(31)),
        ("Mon Dec  7 09:59:59 2026", Some(0)),
        ("Mon, 07 Dec 2026 09:59:59 GMT", Some(0)),
        ("999999999999999999999999999999999999", Some(u64::MAX)),
        ("-3", None),
        ("garbage", None),
    ] {
        assert_eq!(
            retry_after(header, received),
            seconds.map(Duration::from_secs),
            "{header}"
        );
    }
}

#[tokio::test]
async fn explicit_total_and_invalid_call_survive_json_and_sse_conversion() {
    let json = json!({"choices":[{"message":{"tool_calls":[{
        "id":"bad-args","function":{"name":"echo","arguments":"{broken"}}]},
        "finish_reason":"tool_calls"}], "usage":{"total_tokens":0,"prompt_tokens":8}});
    let frames = data(json!({"choices":[], "usage":{"prompt_tokens":8}}))
        + &data(json!({"choices":[{"delta":{"tool_calls":[{
        "index":0,"id":"bad-args","function":{"name":"echo","arguments":"{broken"}}]},
        "finish_reason":"tool_calls"}], "usage":{"total_tokens":23,"prompt_tokens":8}}))
        + done();
    for (streaming, total) in [(false, 0), (true, 23)] {
        let (json, frames) = (json.clone(), frames.clone());
        let server = MockServer::start(move |_| {
            Ok(if streaming {
                sse(&frames)
            } else {
                ProviderResponse::mock_json(200, json.clone())
            })
        });
        let p = provider(&server, TEST_KEY, Duration::from_secs(5));
        let events = collect(p.stream(chat_request("fixture")).await.unwrap()).await;
        assert!(events.iter().any(|event| matches!(event, Ok(StreamEvent::ToolCall(call)) if call.id == "bad-args" && call.args.is_null())), "{events:?}");
        assert!(events.iter().any(|event| matches!(event, Ok(StreamEvent::Usage(usage)) if usage.input == Some(8) && usage.total == Some(total))), "{events:?}");
    }
}

#[tokio::test]
async fn premature_sse_eof_cannot_complete_a_partial_reply() {
    let server = MockServer::start(|_| {
        Ok(sse(data(
            json!({"choices":[{"delta":{"content":"partial"}}]}),
        )))
    });
    let p = provider(&server, TEST_KEY, Duration::from_secs(5));
    let events = collect(p.stream(chat_request("fixture")).await.unwrap()).await;
    assert!(
        matches!(events.as_slice(), [Ok(StreamEvent::TextDelta(text)), Err(ProviderError::Network(_))] if text == "partial"),
        "{events:?}"
    );
}

mod response_boundaries;
mod retry_transport;
