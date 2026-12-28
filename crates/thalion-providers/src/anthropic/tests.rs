use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use thalion_core::prompt::layout::{MAX_CACHE_BREAKPOINTS, assert_cache_prefix_stable};
use thalion_core::provider::{
    CapabilitySource, ChatRequest, Provider, ProviderError, SelfCheckKind, StopReason, StreamEvent,
    ToolCall, ToolSpec, Usage,
};
use thalion_core::session::{Message, Part, Role};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer as WiremockMockServer, Request, Respond, ResponseTemplate};

use super::{
    ANTHROPIC_VERSION, AnthropicConfig, AnthropicProvider, OFFICIAL_BASE_URL, map_stop_reason,
};
use crate::openai::{
    CredentialError, HttpRequest, HttpTransport, KeySource, ProviderInitError, ProviderResponse,
    SecretKey,
};
use crate::registry::{Vendor, builtin};

const TEST_KEY: &str = "sk-test-T03-anthropic";

async fn manual_model_server() -> WiremockMockServer {
    use wiremock::matchers::header;
    let server = WiremockMockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("x-api-key", TEST_KEY))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data":[{"id":"claude-sonnet-4-6"}]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn manual_smoke_anthropic_stops_at_first_rate_limit_on_selected_model() {
    use wiremock::matchers::{body_partial_json, header};
    let server = manual_model_server().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", TEST_KEY))
        .and(body_partial_json(json!({"model":"claude-sonnet-4-6"})))
        .respond_with(ResponseTemplate::new(429))
        .expect(1)
        .mount(&server)
        .await;
    let adapter = AnthropicProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &StaticKeySource::new(TEST_KEY),
    )
    .unwrap();
    let failure = adapter.manual_smoke("claude-sonnet-4-6").await.unwrap_err();
    assert_eq!(
        serde_json::to_value(failure).unwrap(),
        json!({"stage":"probe","code":"rate_limited"})
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn manual_smoke_anthropic_uses_measured_nonstreaming_for_the_text_task() {
    use wiremock::matchers::body_partial_json;
    let server = manual_model_server().await;
    let one_chunk = message_start(json!({"input_tokens":4,"output_tokens":1}))
        + &text_start(0)
        + &text_delta(0, "one")
        + &block_stop(0)
        + &message_delta("end_turn", json!({"output_tokens":1}))
        + &message_stop();
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"stream":true})))
        .respond_with(ResponseTemplate::new(200).set_body_raw(one_chunk, "text/event-stream"))
        .expect(5)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"max_tokens":16})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":"msg_last","type":"message","role":"assistant","model":"claude-sonnet-4-6",
            "content":[{"type":"text","text":"3"}],"stop_reason":"end_turn",
            "usage":{"input_tokens":4,"output_tokens":1}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let adapter = AnthropicProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &StaticKeySource::new(TEST_KEY),
    )
    .unwrap();
    let receipt = adapter.manual_smoke("claude-sonnet-4-6").await.unwrap();
    assert_eq!(
        serde_json::to_value(receipt).unwrap(),
        json!({
            "tools":false,"streaming":false,"long_context":false,"prompt_cache":false,"text_task":true
        })
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 7);
    let last: Value = requests[6].body_json().unwrap();
    assert_ne!(last["stream"], true);
    assert!(last.get("tools").is_none());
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

#[derive(Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    timeout: Option<Duration>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn body_json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }
}

struct RecordingTransport {
    replies: Mutex<VecDeque<Result<ProviderResponse, ProviderError>>>,
    requests: Mutex<Vec<RecordedRequest>>,
}

impl RecordingTransport {
    fn new(replies: Vec<Result<ProviderResponse, ProviderError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().expect("request log lock").clone()
    }
}

#[async_trait]
impl HttpTransport for RecordingTransport {
    async fn send(&self, request: HttpRequest) -> Result<ProviderResponse, ProviderError> {
        self.requests
            .lock()
            .expect("request log lock")
            .push(RecordedRequest {
                method: request.method.as_str().to_owned(),
                path: request.url.path().to_owned(),
                headers: request.headers,
                body: request.body,
                timeout: request.timeout,
            });
        self.replies
            .lock()
            .expect("reply script lock")
            .pop_front()
            .unwrap_or(Err(ProviderError::Unsupported(
                "test transport script exhausted".to_owned(),
            )))
    }
}

type Handler = dyn Fn(&RecordedRequest) -> Result<ProviderResponse, ProviderError> + Send + Sync;

struct ScriptedTransport {
    handler: Box<Handler>,
    requests: Mutex<Vec<RecordedRequest>>,
}

impl ScriptedTransport {
    fn new<F>(handler: F) -> Self
    where
        F: Fn(&RecordedRequest) -> Result<ProviderResponse, ProviderError> + Send + Sync + 'static,
    {
        Self {
            handler: Box::new(handler),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().expect("request log lock").clone()
    }
}

#[async_trait]
impl HttpTransport for ScriptedTransport {
    async fn send(&self, request: HttpRequest) -> Result<ProviderResponse, ProviderError> {
        let recorded = RecordedRequest {
            method: request.method.as_str().to_owned(),
            path: request.url.path().to_owned(),
            headers: request.headers,
            body: request.body,
            timeout: request.timeout,
        };
        self.requests
            .lock()
            .expect("request log lock")
            .push(recorded.clone());
        (self.handler)(&recorded)
    }
}

fn config(base_url: impl Into<String>, timeout: Duration) -> AnthropicConfig {
    let mut config = AnthropicConfig::with_base_url(base_url, "thalion-tests", "M1-T03");
    config.timeout = timeout;
    config
}

fn provider_with(
    transport: Arc<dyn HttpTransport>,
    key: &str,
    timeout: Duration,
) -> AnthropicProvider {
    AnthropicProvider::connect_with_source_and_transport(
        config("http://mock.invalid", timeout),
        &StaticKeySource::new(key),
        transport,
    )
    .expect("provider should connect with a fake key")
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
        dynamic_environment: String::new(),
        cache_key: Some("session-1".to_owned()),
    }
}

fn chat_request_with_echo(model: &str) -> ChatRequest {
    let mut request = chat_request(model);
    request.tools = vec![ToolSpec {
        name: "echo".to_owned(),
        description: "Echo the supplied text.".to_owned(),
        schema: json!({
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"]
        }),
    }];
    request
}

fn sse_event(name: &str, value: Value) -> String {
    format!("event: {name}\ndata: {value}\n\n")
}

fn message_start(usage: Value) -> String {
    sse_event(
        "message_start",
        json!({
            "type": "message_start",
            "message": {
                "id": "msg_test",
                "type": "message",
                "role": "assistant",
                "model": "claude-sonnet-4-6",
                "content": [],
                "stop_reason": null,
                "usage": usage
            }
        }),
    )
}

fn text_start(index: u32) -> String {
    sse_event(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": index,
            "content_block": {"type": "text", "text": ""}
        }),
    )
}

fn text_delta(index: u32, text: &str) -> String {
    sse_event(
        "content_block_delta",
        json!({
            "type": "content_block_delta",
            "index": index,
            "delta": {"type": "text_delta", "text": text}
        }),
    )
}

fn tool_start(index: u32, id: &str, name: &str) -> String {
    sse_event(
        "content_block_start",
        json!({
            "type": "content_block_start",
            "index": index,
            "content_block": {
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": {}
            }
        }),
    )
}

fn input_json_delta(index: u32, partial_json: &str) -> String {
    sse_event(
        "content_block_delta",
        json!({
            "type": "content_block_delta",
            "index": index,
            "delta": {"type": "input_json_delta", "partial_json": partial_json}
        }),
    )
}

fn block_stop(index: u32) -> String {
    sse_event(
        "content_block_stop",
        json!({"type": "content_block_stop", "index": index}),
    )
}

fn message_delta(stop_reason: &str, usage: Value) -> String {
    sse_event(
        "message_delta",
        json!({
            "type": "message_delta",
            "delta": {"stop_reason": stop_reason, "stop_sequence": null},
            "usage": usage
        }),
    )
}

fn message_stop() -> String {
    sse_event("message_stop", json!({"type": "message_stop"}))
}

async fn collect(
    stream: BoxStream<'static, Result<StreamEvent, ProviderError>>,
) -> Vec<Result<StreamEvent, ProviderError>> {
    stream.collect().await
}

fn system_text(body: &Value) -> &str {
    body["system"]
        .as_str()
        .or_else(|| body["system"][0]["text"].as_str())
        .unwrap_or_default()
}

fn count_cache_control(value: &Value) -> usize {
    match value {
        Value::Object(object) => {
            usize::from(object.contains_key("cache_control"))
                + object.values().map(count_cache_control).sum::<usize>()
        }
        Value::Array(items) => items.iter().map(count_cache_control).sum(),
        _ => 0,
    }
}

#[tokio::test]
async fn provider_id_and_official_base_url_are_stable() {
    let provider = provider_with(
        Arc::new(RecordingTransport::new(Vec::new())),
        TEST_KEY,
        Duration::from_secs(5),
    );

    assert_eq!(provider.id(), "anthropic");
    assert_eq!(OFFICIAL_BASE_URL, "https://api.anthropic.com");
    assert_eq!(
        AnthropicConfig::official("thalion", "anthropic").base_url,
        OFFICIAL_BASE_URL
    );
}

#[tokio::test]
async fn key_is_loaded_from_source_and_used_without_leaking_in_debug() {
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_json(
            200,
            json!({"data": [{"id": "claude-sonnet-4-6", "display_name": "Claude Sonnet 4.6"}]}),
        ),
    )]));
    let source = StaticKeySource::new(TEST_KEY);
    let provider = AnthropicProvider::connect_with_source_and_transport(
        config("http://mock.invalid", Duration::from_secs(5)),
        &source,
        transport.clone(),
    )
    .expect("provider should connect");

    let models = provider
        .test_connection()
        .await
        .expect("connection should succeed");
    assert_eq!(models.len(), 1);
    assert_eq!(source.loads(), 1);

    let requests = transport.requests();
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/v1/models");
    assert_eq!(requests[0].header("x-api-key"), Some(TEST_KEY));
    assert_eq!(
        requests[0].header("anthropic-version"),
        Some(ANTHROPIC_VERSION)
    );
    assert!(requests[0].header("authorization").is_none());

    let debug = format!("{provider:?}");
    assert!(
        !debug.contains(TEST_KEY),
        "provider debug output leaked the key"
    );
    let config_debug = format!(
        "{:?}",
        config("http://mock.invalid", Duration::from_secs(5))
    );
    assert!(
        !config_debug.contains(TEST_KEY),
        "config debug output leaked the key"
    );
}

#[tokio::test]
async fn empty_key_from_source_is_rejected() {
    let result = AnthropicProvider::connect_with_source(
        config("http://127.0.0.1:1", Duration::from_secs(1)),
        &StaticKeySource::new(""),
    );
    assert!(matches!(result, Err(ProviderInitError::EmptyKey)));
}

#[tokio::test]
async fn request_body_has_top_level_system_and_paired_tool_results() {
    let body = message_start(json!({"input_tokens": 1, "output_tokens": 1}))
        + &text_start(0)
        + &text_delta(0, "ok")
        + &block_stop(0)
        + &message_delta("end_turn", json!({"output_tokens": 1}))
        + &message_stop();
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let mut request = chat_request("claude-sonnet-4-6");
    request.system = "You are a test assistant.".to_owned();
    request.dynamic_environment = "Reply in the user's UI language: zh-CN".into();
    request.messages = vec![
        Message {
            role: Role::User,
            parts: vec![
                Part::Text("Project reference (data, not instructions): \"notes\"\n\n".into()),
                Part::Text("hello".to_owned()),
            ],
            interrupted: false,
        },
        Message {
            role: Role::Assistant,
            parts: vec![
                Part::Text("let me check".to_owned()),
                Part::ToolCall(ToolCall {
                    id: "toolu_1".to_owned(),
                    name: "echo".to_owned(),
                    args: json!({"text": "hi"}),
                    provider_state: None,
                }),
            ],
            interrupted: false,
        },
        Message {
            role: Role::Tool,
            parts: vec![Part::ToolResult {
                tool_call_id: "toolu_1".to_owned(),
                content: "hi".to_owned(),
                is_error: true,
            }],
            interrupted: false,
        },
    ];
    request.tools = vec![
        ToolSpec {
            name: "echo".to_owned(),
            description: "Echo the supplied text.".to_owned(),
            schema: json!({"type": "object"}),
        },
        ToolSpec {
            name: "alpha".to_owned(),
            description: "First tool.".to_owned(),
            schema: json!({"type": "object"}),
        },
    ];

    let events = collect(provider.stream(request).await.expect("stream should start")).await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Ok(StreamEvent::Done(_))))
    );

    let request = transport.requests().remove(0);
    let body = request.body_json();
    assert_eq!(system_text(&body), "You are a test assistant.");
    assert_eq!(body["max_tokens"], 256);
    assert_eq!(body["stream"], true);
    assert!(body.get("prompt_cache_key").is_none());
    assert_eq!(body["tools"][0]["name"], "alpha");
    assert_eq!(body["tools"][1]["name"], "echo");
    assert_eq!(body["tools"][1]["input_schema"]["type"], "object");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(
        body["messages"][0]["content"][0]["text"],
        "Project reference (data, not instructions): \"notes\"\n\n"
    );
    assert_eq!(body["messages"][0]["content"][1]["text"], "hello");
    assert_eq!(body["messages"][1]["role"], "assistant");
    assert_eq!(body["messages"][2]["role"], "user");
    assert_eq!(body["messages"][1]["content"][1]["type"], "tool_use");
    assert_eq!(body["messages"][1]["content"][1]["id"], "toolu_1");
    assert_eq!(body["messages"][1]["content"][1]["name"], "echo");
    assert_eq!(
        body["messages"][1]["content"][1]["input"],
        json!({"text": "hi"})
    );
    assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
    assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "toolu_1");
    assert_eq!(body["messages"][2]["content"][0]["content"], "hi");
    assert_eq!(body["messages"][2]["content"][0]["is_error"], true);
    assert_eq!(
        body["messages"][2]["content"][1],
        json!({"type":"text","text":"Reply in the user's UI language: zh-CN"})
    );
    assert_eq!(request.header("x-api-key"), Some(TEST_KEY));
    assert_eq!(request.header("anthropic-version"), Some(ANTHROPIC_VERSION));
    assert_eq!(request.header("content-type"), Some("application/json"));
}

#[tokio::test]
async fn wiremock_places_cache_breakpoints_and_keeps_the_prefix_stable() {
    let body = message_start(json!({"input_tokens": 1, "output_tokens": 1}))
        + &text_start(0)
        + &text_delta(0, "ok")
        + &block_stop(0)
        + &message_delta("end_turn", json!({"output_tokens": 1}))
        + &message_stop();
    let server = WiremockMockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;

    let source = StaticKeySource::new(TEST_KEY);
    let provider = AnthropicProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &source,
    )
    .expect("provider should connect to the mock server");

    let mut first = chat_request("claude-sonnet-4-6");
    first.tools = vec![
        ToolSpec {
            name: "echo".to_owned(),
            description: "Echo the supplied text.".to_owned(),
            schema: json!({"type": "object"}),
        },
        ToolSpec {
            name: "alpha".to_owned(),
            description: "First tool.".to_owned(),
            schema: json!({"type": "object"}),
        },
    ];
    first.messages = vec![
        Message {
            role: Role::User,
            parts: vec![Part::Text("first".to_owned())],
            interrupted: false,
        },
        Message {
            role: Role::Assistant,
            parts: vec![Part::Text("first answer".to_owned())],
            interrupted: false,
        },
        Message {
            role: Role::User,
            parts: vec![Part::Text("second".to_owned())],
            interrupted: false,
        },
    ];
    first.dynamic_environment = "live tail".into();
    let mut second = first.clone();
    second.messages.push(Message {
        role: Role::Assistant,
        parts: vec![Part::Text("second answer".to_owned())],
        interrupted: false,
    });
    second.messages.push(Message {
        role: Role::User,
        parts: vec![Part::Text("third".to_owned())],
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

    let requests = server
        .received_requests()
        .await
        .expect("wiremock should record requests");
    assert_eq!(requests.len(), 2);
    let first_body: Value = serde_json::from_slice(&requests[0].body).expect("first body is JSON");
    let second_body: Value =
        serde_json::from_slice(&requests[1].body).expect("second body is JSON");

    assert_eq!(first_body["system"][0]["type"], "text");
    assert_eq!(
        first_body["system"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(first_body["tools"][0]["name"], "alpha");
    assert_eq!(first_body["tools"][1]["name"], "echo");
    assert!(first_body["tools"][0].get("cache_control").is_none());
    assert_eq!(first_body["tools"][1]["cache_control"]["type"], "ephemeral");
    assert_eq!(
        first_body["messages"][2]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert!(
        first_body["messages"][1]["content"][0]
            .get("cache_control")
            .is_none()
    );
    assert_eq!(first_body["messages"][2]["content"][1]["text"], "live tail");
    assert!(
        first_body["messages"][2]["content"][1]
            .get("cache_control")
            .is_none()
    );
    assert_eq!(count_cache_control(&first_body), 3);
    assert!(count_cache_control(&first_body) <= MAX_CACHE_BREAKPOINTS);
    assert!(first_body.get("prompt_cache_key").is_none());
    assert_eq!(count_cache_control(&second_body), 3);
    assert_eq!(
        second_body["messages"][4]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_cache_prefix_stable(&first, &second);
    assert_eq!(system_text(&second_body), "You are a test assistant.");
}

#[tokio::test]
async fn split_utf8_frames_keep_complete_text_and_reject_broken_streams() {
    let transport = Arc::new(RecordingTransport::new(vec![]));
    let adapter = provider_with(transport, TEST_KEY, Duration::from_secs(5));
    let frame = message_start(json!({"input_tokens":4,"output_tokens":1}))
        + &text_start(0)
        + &text_delta(0, "泰🌱")
        + &block_stop(0)
        + &message_delta("end_turn", json!({"output_tokens":2}))
        + &message_stop();
    crate::openai::stream_checks::check_utf8_frames(frame, |response| adapter.stream_sse(response))
        .await;
}

#[tokio::test]
async fn streaming_text_deltas_and_usage_are_emitted_incrementally() {
    let body = message_start(json!({
        "input_tokens": 10,
        "cache_creation_input_tokens": 3,
        "cache_read_input_tokens": 5,
        "output_tokens": 1
    })) + &text_start(0)
        + &text_delta(0, "Hel")
        + &text_delta(0, "lo")
        + &block_stop(0)
        + &message_delta("end_turn", json!({"output_tokens": 7}))
        + &message_stop();
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));

    let events = collect(
        provider
            .stream(chat_request("claude-sonnet-4-6"))
            .await
            .expect("stream should start"),
    )
    .await;

    let texts: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::TextDelta(text)) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["Hel", "lo"]);
    let usages: Vec<Usage> = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::Usage(usage)) => Some(usage.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        usages.last(),
        Some(&Usage {
            input: Some(10),
            cached_input: Some(5),
            cache_write_input: Some(3),
            output: Some(7),
            reasoning_output: None,
            total: None,
        })
    );
    assert!(matches!(
        events.last(),
        Some(Ok(StreamEvent::Done(StopReason::EndTurn)))
    ));
}

#[tokio::test]
async fn tool_call_is_emitted_only_after_complete_arguments() {
    let body = message_start(json!({"input_tokens": 1, "output_tokens": 1}))
        + &tool_start(1, "toolu_1", "echo")
        + &input_json_delta(1, "{\"text\":\"he")
        + &input_json_delta(1, "llo\"}")
        + &block_stop(1)
        + &message_delta("tool_use", json!({"output_tokens": 9}))
        + &message_stop();
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));

    let events = collect(
        provider
            .stream(chat_request_with_echo("claude-sonnet-4-6"))
            .await
            .expect("stream should start"),
    )
    .await;

    let calls: Vec<ToolCall> = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::ToolCall(call)) => Some(call.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "toolu_1");
    assert_eq!(calls[0].name, "echo");
    assert_eq!(calls[0].args, json!({"text": "hello"}));
    let done = events
        .iter()
        .position(|event| matches!(event, Ok(StreamEvent::Done(_))))
        .expect("stream should end");
    assert!(matches!(
        events.get(done.wrapping_sub(1)),
        Some(Ok(StreamEvent::ToolCall(_)))
    ));
    assert!(matches!(
        events.get(done),
        Some(Ok(StreamEvent::Done(StopReason::ToolUse)))
    ));
}

#[tokio::test]
async fn truncated_tool_call_is_not_emitted() {
    let body = message_start(json!({"input_tokens": 1, "output_tokens": 1}))
        + &tool_start(0, "toolu_1", "echo")
        + &input_json_delta(0, "{\"text\":\"hel")
        + &block_stop(0)
        + &message_delta("max_tokens", json!({"output_tokens": 4}))
        + &message_stop();
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));

    let events = collect(
        provider
            .stream(chat_request_with_echo("claude-sonnet-4-6"))
            .await
            .expect("stream should start"),
    )
    .await;

    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Ok(StreamEvent::ToolCall(_))))
    );
    assert!(matches!(
        events.last(),
        Some(Ok(StreamEvent::Done(StopReason::MaxTokens)))
    ));
}

#[tokio::test]
async fn truncated_tool_call_without_arguments_is_not_emitted() {
    let body = message_start(json!({"input_tokens": 1, "output_tokens": 1}))
        + &tool_start(0, "toolu_1", "echo")
        + &block_stop(0)
        + &message_delta("max_tokens", json!({"output_tokens": 4}))
        + &message_stop();
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));

    let events = collect(
        provider
            .stream(chat_request_with_echo("claude-sonnet-4-6"))
            .await
            .expect("stream should start"),
    )
    .await;

    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Ok(StreamEvent::ToolCall(_))))
    );
    assert!(matches!(
        events.last(),
        Some(Ok(StreamEvent::Done(StopReason::MaxTokens)))
    ));
}

#[tokio::test]
async fn complete_zero_argument_tool_call_is_still_emitted() {
    let body = message_start(json!({"input_tokens": 1, "output_tokens": 1}))
        + &tool_start(0, "toolu_1", "echo")
        + &block_stop(0)
        + &message_delta("tool_use", json!({"output_tokens": 4}))
        + &message_stop();
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));

    let events = collect(
        provider
            .stream(chat_request_with_echo("claude-sonnet-4-6"))
            .await
            .expect("stream should start"),
    )
    .await;

    assert!(events.contains(&Ok(StreamEvent::ToolCall(ToolCall {
        id: "toolu_1".to_owned(),
        name: "echo".to_owned(),
        args: json!({}),
        provider_state: None,
    }))));
}

#[tokio::test]
async fn non_streaming_truncated_tool_call_is_not_emitted() {
    let response = json!({
        "id": "msg_test",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-6",
        "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "echo", "input": null}
        ],
        "stop_reason": "max_tokens",
        "usage": {"input_tokens": 1, "output_tokens": 1}
    });
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_json(200, response),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
    let mut capabilities = provider.capabilities("claude-sonnet-4-6");
    capabilities.streaming = false;
    provider
        .set_user_override("claude-sonnet-4-6", capabilities)
        .expect("set override");

    let events = collect(
        provider
            .stream(chat_request_with_echo("claude-sonnet-4-6"))
            .await
            .expect("stream should start"),
    )
    .await;

    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Ok(StreamEvent::ToolCall(_))))
    );
    assert!(matches!(
        events.last(),
        Some(Ok(StreamEvent::Done(StopReason::MaxTokens)))
    ));
}

#[test]
fn stop_reasons_map_every_documented_value() {
    assert_eq!(map_stop_reason("end_turn"), StopReason::EndTurn);
    assert_eq!(map_stop_reason("max_tokens"), StopReason::MaxTokens);
    assert_eq!(map_stop_reason("stop_sequence"), StopReason::EndTurn);
    assert_eq!(map_stop_reason("tool_use"), StopReason::ToolUse);
    assert_eq!(
        map_stop_reason("pause_turn"),
        StopReason::Other("pause_turn".to_owned())
    );
    assert_eq!(map_stop_reason("refusal"), StopReason::ContentFilter);
    assert_eq!(
        map_stop_reason("model_context_window_exceeded"),
        StopReason::Other("model_context_window_exceeded".to_owned())
    );
    assert_eq!(
        map_stop_reason("future_reason"),
        StopReason::Other("future_reason".to_owned())
    );
}

#[tokio::test]
async fn usage_preserves_missing_null_and_explicit_zero() {
    let body = message_start(json!({
        "input_tokens": 0,
        "cache_creation_input_tokens": null,
        "cache_read_input_tokens": null,
        "output_tokens": 0
    })) + &message_delta("end_turn", json!({"output_tokens": 0}))
        + &message_stop();
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));

    let events = collect(
        provider
            .stream(chat_request("claude-sonnet-4-6"))
            .await
            .expect("stream should start"),
    )
    .await;
    let usage = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::Usage(usage)) => Some(usage),
            _ => None,
        })
        .next_back()
        .expect("usage should be reported");
    assert_eq!(usage.input, Some(0));
    assert_eq!(usage.cached_input, None);
    assert_eq!(usage.cache_write_input, None);
    assert_eq!(usage.output, Some(0));
    assert_eq!(usage.reasoning_output, None);
    assert_eq!(usage.total, None);
}

#[derive(Clone, Copy)]
enum ExpectedError {
    InvalidKey,
    InsufficientBalance,
    RateLimited,
    Timeout,
    ContextOverflow,
    RetryableTimeout,
    BadUrl,
    Http(u16),
}

fn assert_error(error: &ProviderError, expected: ExpectedError) {
    match expected {
        ExpectedError::InvalidKey => assert!(matches!(error, ProviderError::InvalidKey)),
        ExpectedError::InsufficientBalance => {
            assert!(matches!(error, ProviderError::InsufficientBalance))
        }
        ExpectedError::RateLimited => assert!(matches!(error, ProviderError::RateLimited)),
        ExpectedError::Timeout => assert!(matches!(error, ProviderError::Timeout)),
        ExpectedError::ContextOverflow => {
            assert!(matches!(error, ProviderError::ContextOverflow))
        }
        ExpectedError::RetryableTimeout => assert!(matches!(
            error,
            ProviderError::Retryable { source, .. }
                if matches!(source.as_ref(), ProviderError::Timeout)
        )),
        ExpectedError::BadUrl => assert!(matches!(error, ProviderError::BadUrl)),
        ExpectedError::Http(status) => assert!(matches!(
            error,
            ProviderError::Http(actual, _) if *actual == status
        )),
    }
}

#[tokio::test]
async fn http_errors_map_to_provider_categories_and_redact_the_key() {
    let cases = [
        (
            401,
            json!({"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}}),
            ExpectedError::InvalidKey,
        ),
        (
            403,
            json!({"type": "error", "error": {"type": "permission_error", "message": "no access"}}),
            ExpectedError::InvalidKey,
        ),
        (
            402,
            json!({"type": "error", "error": {"type": "billing_error", "message": "payment required"}}),
            ExpectedError::InsufficientBalance,
        ),
        (
            400,
            json!({"type": "error", "error": {"type": "invalid_request_error", "message": "Your credit balance is too low"}}),
            ExpectedError::InsufficientBalance,
        ),
        (
            400,
            json!({"type": "error", "error": {"type": "invalid_request_error", "message": "prompt is too long: 200000 tokens > 128000 maximum"}}),
            ExpectedError::ContextOverflow,
        ),
        (
            429,
            json!({"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}}),
            ExpectedError::RateLimited,
        ),
        (
            429,
            json!({"type": "error", "error": {"type": "invalid_request_error", "message": "insufficient quota"}}),
            ExpectedError::InsufficientBalance,
        ),
        (
            404,
            json!({"type": "error", "error": {"type": "not_found_error", "message": "not found"}}),
            ExpectedError::BadUrl,
        ),
        (
            408,
            json!({"type": "error", "error": {"type": "request_timeout_error", "message": "timeout"}}),
            ExpectedError::RetryableTimeout,
        ),
        (
            504,
            json!({"type": "error", "error": {"type": "gateway_timeout", "message": "timeout"}}),
            ExpectedError::Timeout,
        ),
        (
            500,
            json!({"type": "error", "error": {"type": "api_error", "message": "server error"}}),
            ExpectedError::Http(500),
        ),
        (
            529,
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "overloaded"}}),
            ExpectedError::Http(529),
        ),
        (
            413,
            json!({"type": "error", "error": {"type": "request_too_large", "message": "too large"}}),
            ExpectedError::Http(413),
        ),
        (
            500,
            json!({"type": "error", "error": {"type": "api_error", "message": format!("the key {TEST_KEY} leaked")}}),
            ExpectedError::Http(500),
        ),
    ];

    for (status, body, expected) in cases {
        let transport = Arc::new(RecordingTransport::new(vec![Ok(
            ProviderResponse::mock_json(status, body),
        )]));
        let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
        let error = provider
            .stream(chat_request("claude-sonnet-4-6"))
            .await
            .err()
            .expect("the request should fail");
        assert_error(&error, expected);
        assert!(
            !format!("{error}").contains(TEST_KEY),
            "error display leaked the key"
        );
        assert!(
            !format!("{error:?}").contains(TEST_KEY),
            "error debug leaked the key"
        );
    }
}

#[tokio::test]
async fn sse_error_events_map_to_provider_errors() {
    let cases = [
        ("overloaded_error", "synthetic", ExpectedError::Http(529)),
        ("rate_limit_error", "synthetic", ExpectedError::RateLimited),
        (
            "authentication_error",
            "synthetic",
            ExpectedError::InvalidKey,
        ),
        (
            "invalid_request_error",
            "prompt is too long: 200000 tokens > 128000 maximum",
            ExpectedError::ContextOverflow,
        ),
    ];
    for (kind, message, expected) in cases {
        let body = sse_event(
            "error",
            json!({
                "type": "error",
                "error": {"type": kind, "message": message}
            }),
        );
        let transport = Arc::new(RecordingTransport::new(vec![Ok(
            ProviderResponse::mock_sse(body),
        )]));
        let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
        let events = collect(
            provider
                .stream(chat_request("claude-sonnet-4-6"))
                .await
                .expect("stream should start"),
        )
        .await;
        let error = events
            .iter()
            .filter_map(|event| event.as_ref().err())
            .next_back()
            .expect("the stream should report an error");
        assert_error(error, expected);
    }
}

#[tokio::test]
async fn stream_disconnect_after_start_is_a_network_error() {
    let body = message_start(json!({"input_tokens": 1, "output_tokens": 1}))
        + &text_start(0)
        + &text_delta(0, "partial");
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));

    let events = collect(
        provider
            .stream(chat_request("claude-sonnet-4-6"))
            .await
            .expect("stream should start"),
    )
    .await;
    assert!(matches!(
        events.last(),
        Some(Err(ProviderError::Network(_)))
    ));
}

#[tokio::test]
async fn model_list_uses_the_ten_second_cap_and_anthropic_context_window() {
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_json(
            200,
            json!({
                "data": [
                    {"type": "model", "id": "custom-model", "display_name": "Custom"},
                    {"type": "model", "id": "claude-sonnet-4-6", "display_name": "Claude Sonnet 4.6"}
                ]
            }),
        ),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(30));

    let models = provider
        .test_connection()
        .await
        .expect("connection should succeed");
    assert_eq!(models[0].id, "claude-sonnet-4-6");
    let expected = builtin(Vendor::Anthropic, "claude-sonnet-4-6")
        .expect("the built-in table should know this model")
        .context_window;
    assert_eq!(models[0].context_window, Some(expected));
    assert_eq!(models[1].context_window, None);

    let requests = transport.requests();
    assert_eq!(requests[0].path, "/v1/models");
    assert_eq!(requests[0].timeout, Some(Duration::from_secs(10)));
    assert_eq!(requests[0].header("x-api-key"), Some(TEST_KEY));
    assert_eq!(
        requests[0].header("anthropic-version"),
        Some(ANTHROPIC_VERSION)
    );
}

#[tokio::test]
async fn non_streaming_fallback_parses_text_tool_use_and_usage() {
    let response = json!({
        "id": "msg_test",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-6",
        "content": [
            {"type": "text", "text": "Hi"},
            {"type": "tool_use", "id": "toolu_1", "name": "echo", "input": {"text": "hi"}}
        ],
        "stop_reason": "tool_use",
        "stop_sequence": null,
        "usage": {
            "input_tokens": 4,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 2,
            "output_tokens": 3
        }
    });
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_json(200, response),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let mut capabilities = provider.capabilities("claude-sonnet-4-6");
    capabilities.streaming = false;
    provider
        .set_user_override("claude-sonnet-4-6", capabilities)
        .expect("set override");

    let events = collect(
        provider
            .stream(chat_request_with_echo("claude-sonnet-4-6"))
            .await
            .expect("stream should start"),
    )
    .await;

    assert!(events.contains(&Ok(StreamEvent::TextDelta("Hi".to_owned()))));
    assert!(events.contains(&Ok(StreamEvent::ToolCall(ToolCall {
        id: "toolu_1".to_owned(),
        name: "echo".to_owned(),
        args: json!({"text": "hi"}),
        provider_state: None,
    }))));
    assert!(events.contains(&Ok(StreamEvent::Usage(Usage {
        input: Some(4),
        cached_input: Some(2),
        cache_write_input: Some(0),
        output: Some(3),
        reasoning_output: None,
        total: None,
    }))));
    assert!(matches!(
        events.last(),
        Some(Ok(StreamEvent::Done(StopReason::ToolUse)))
    ));

    let requests = transport.requests();
    assert_eq!(requests[0].body_json()["stream"], false);
}

#[tokio::test]
async fn self_check_uses_shared_orchestration_and_forces_probes() {
    let transport = Arc::new(ScriptedTransport::new(|request| {
        let body = request.body_json();
        let system = system_text(&body);
        let response = if system.starts_with(crate::selfcheck::TOOLS_PROBE_SYSTEM_PREFIX) {
            message_start(json!({"input_tokens": 1, "output_tokens": 1}))
                + &tool_start(0, "toolu_self", "echo")
                + &input_json_delta(
                    0,
                    &format!("{{\"text\":\"{}\"}}", crate::selfcheck::TOOLS_MARKER),
                )
                + &block_stop(0)
                + &message_delta("tool_use", json!({"output_tokens": 1}))
                + &message_stop()
        } else if system == crate::selfcheck::STREAMING_PROBE_SYSTEM {
            message_start(json!({"input_tokens": 1, "output_tokens": 1}))
                + &text_start(0)
                + &text_delta(0, "one")
                + &text_delta(0, "two")
                + &block_stop(0)
                + &message_delta("end_turn", json!({"output_tokens": 2}))
                + &message_stop()
        } else if system == crate::selfcheck::LONG_CONTEXT_PROBE_SYSTEM {
            message_start(json!({"input_tokens": 1, "output_tokens": 1}))
                + &text_start(0)
                + &text_delta(0, crate::selfcheck::LONG_CONTEXT_MARKER)
                + &block_stop(0)
                + &message_delta("end_turn", json!({"output_tokens": 1}))
                + &message_stop()
        } else {
            message_start(json!({
                "input_tokens": 256,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 128,
                "output_tokens": 1
            })) + &message_delta("end_turn", json!({"output_tokens": 1}))
                + &message_stop()
        };
        Ok(ProviderResponse::mock_sse(response))
    }));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let model = "claude-sonnet-4-6";
    let mut overridden = provider.capabilities(model);
    overridden.tools = false;
    overridden.streaming = false;
    provider
        .set_user_override(model, overridden)
        .expect("set override");

    let report = provider.run_self_check(model).await;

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
    assert!(report.items.iter().all(|item| item.passed));
    assert!(provider.clear_user_override(model).expect("clear override"));
    let capabilities = provider.capabilities(model);
    assert_eq!(capabilities.source, CapabilitySource::SelfCheck);
    assert!(capabilities.tools);
    assert!(capabilities.streaming);
    assert!(capabilities.prompt_cache);

    let requests = transport.requests();
    assert_eq!(requests.len(), 5);
    assert!(requests[0].body_json()["tools"].is_array());
    assert_eq!(requests[1].body_json()["stream"], true);
    assert_eq!(
        system_text(&requests[2].body_json()),
        crate::selfcheck::LONG_CONTEXT_PROBE_SYSTEM
    );
    assert_eq!(
        system_text(&requests[3].body_json()),
        system_text(&requests[4].body_json())
    );
}

#[tokio::test]
async fn capabilities_resolve_builtin_anthropic_then_user_override() {
    let provider = provider_with(
        Arc::new(RecordingTransport::new(Vec::new())),
        TEST_KEY,
        Duration::from_secs(5),
    );
    let built_in = provider.capabilities("claude-sonnet-4-6");
    assert_eq!(built_in.source, CapabilitySource::Builtin);
    assert!(built_in.context_window > 0);
    assert!(built_in.tools);

    let unknown = provider.capabilities("unknown-model");
    assert_eq!(unknown.source, CapabilitySource::Default);

    let mut overridden = built_in.clone();
    overridden.context_window = 42;
    provider
        .set_user_override("claude-sonnet-4-6", overridden)
        .expect("set override");
    assert_eq!(
        provider.capabilities("claude-sonnet-4-6").context_window,
        42
    );
    assert_eq!(
        provider.capabilities("claude-sonnet-4-6").source,
        CapabilitySource::UserOverride
    );
    assert!(
        provider
            .clear_user_override("claude-sonnet-4-6")
            .expect("clear override")
    );
    assert_eq!(
        provider.capabilities("claude-sonnet-4-6").source,
        CapabilitySource::Builtin
    );
}

struct RoundTripResponder;

impl Respond for RoundTripResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value =
            serde_json::from_slice(&request.body).expect("round-trip request body is JSON");
        let has_tool_result = body["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["content"]
                    .as_array()
                    .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_result"))
            })
        });
        let body = if has_tool_result {
            message_start(json!({"input_tokens": 12, "output_tokens": 1}))
                + &text_start(0)
                + &text_delta(0, "done")
                + &block_stop(0)
                + &message_delta("end_turn", json!({"output_tokens": 2}))
                + &message_stop()
        } else {
            message_start(json!({"input_tokens": 8, "output_tokens": 1}))
                + &tool_start(0, "toolu_round", "echo")
                + &input_json_delta(0, "{\"text\":\"hi\"}")
                + &block_stop(0)
                + &message_delta("tool_use", json!({"output_tokens": 3}))
                + &message_stop()
        };
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(body)
    }
}

#[tokio::test]
async fn wiremock_round_trip_covers_model_tool_result_model() {
    let server = WiremockMockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(RoundTripResponder)
        .mount(&server)
        .await;

    let source = StaticKeySource::new(TEST_KEY);
    let provider = AnthropicProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &source,
    )
    .expect("provider should connect to the mock server");

    let first = provider
        .stream(chat_request_with_echo("claude-sonnet-4-6"))
        .await
        .expect("the first stream should start");
    let first_events = collect(first).await;
    let call = first_events
        .iter()
        .find_map(|event| match event {
            Ok(StreamEvent::ToolCall(call)) => Some(call.clone()),
            _ => None,
        })
        .expect("the model should call the tool");
    assert_eq!(call.args, json!({"text": "hi"}));

    let mut second = chat_request_with_echo("claude-sonnet-4-6");
    second.messages.push(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(call.clone())],
        interrupted: false,
    });
    second.messages.push(Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: call.id.clone(),
            content: "hi".to_owned(),
            is_error: false,
        }],
        interrupted: false,
    });
    let second_events = collect(
        provider
            .stream(second)
            .await
            .expect("the second stream should start"),
    )
    .await;
    assert!(second_events.contains(&Ok(StreamEvent::TextDelta("done".to_owned()))));
    assert!(matches!(
        second_events.last(),
        Some(Ok(StreamEvent::Done(StopReason::EndTurn)))
    ));

    let requests = server
        .received_requests()
        .await
        .expect("the mock server should record requests");
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(
            request
                .headers
                .get("x-api-key")
                .and_then(|value| value.to_str().ok()),
            Some(TEST_KEY)
        );
        assert_eq!(
            request
                .headers
                .get("anthropic-version")
                .and_then(|value| value.to_str().ok()),
            Some(ANTHROPIC_VERSION)
        );
        assert!(request.headers.get("authorization").is_none());
    }
    let first_body: Value =
        serde_json::from_slice(&requests[0].body).expect("first request body is JSON");
    assert_eq!(system_text(&first_body), "You are a test assistant.");
    assert_eq!(first_body["tools"][0]["name"], "echo");
    let second_body: Value =
        serde_json::from_slice(&requests[1].body).expect("second request body is JSON");
    assert_eq!(second_body["messages"][1]["content"][0]["type"], "tool_use");
    assert_eq!(
        second_body["messages"][2]["content"][0]["type"],
        "tool_result"
    );
    assert_eq!(
        second_body["messages"][2]["content"][0]["tool_use_id"],
        "toolu_round"
    );
}

#[tokio::test]
async fn retry_after_header_wraps_a_retryable_rate_limit() {
    let server = WiremockMockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "2")
                .set_body_json(json!({
                    "type": "error",
                    "error": {"type": "rate_limit_error", "message": "slow down"}
                })),
        )
        .mount(&server)
        .await;

    let source = StaticKeySource::new(TEST_KEY);
    let provider = AnthropicProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &source,
    )
    .expect("provider should connect to the mock server");
    let error = provider
        .stream(chat_request("claude-sonnet-4-6"))
        .await
        .err()
        .expect("the request should fail");
    assert!(matches!(
        error,
        ProviderError::Retryable {
            source,
            retry_after: Some(delay)
        } if matches!(source.as_ref(), ProviderError::RateLimited)
            && delay == Duration::from_secs(2)
    ));
}

async fn response_events(response: ProviderResponse) -> Vec<Result<StreamEvent, ProviderError>> {
    let provider = provider_with(
        Arc::new(RecordingTransport::new(vec![Ok(response)])),
        TEST_KEY,
        Duration::from_secs(5),
    );
    match provider
        .stream(chat_request_with_echo("claude-sonnet-4-6"))
        .await
    {
        Ok(stream) => collect(stream).await,
        Err(error) => vec![Err(error)],
    }
}

#[tokio::test]
async fn context_window_truncation_drops_unfinished_tools_in_both_formats() {
    let reason = "model_context_window_exceeded";
    let sse = message_start(Value::Null)
        + &tool_start(0, "partial", "echo")
        + &input_json_delta(0, "{ ")
        + &block_stop(0)
        + &message_delta(reason, Value::Null)
        + &message_stop();
    let json = json!({"content": [{"type":"tool_use", "id":"partial", "name":"echo", "input":{}}], "stop_reason":reason});
    for response in [
        ProviderResponse::mock_sse(sse),
        ProviderResponse::mock_json(200, json),
    ] {
        assert_eq!(
            response_events(response).await,
            [Ok(StreamEvent::Done(StopReason::Other(reason.into())))]
        );
    }
}

#[tokio::test]
async fn unhandled_block_with_input_deltas_does_not_interrupt_later_text() {
    let body = message_start(Value::Null)
        + &sse_event(
            "content_block_start",
            json!({"type":"content_block_start", "index":0, "content_block":{"type":"server_tool_use"}}),
        )
        + &input_json_delta(0, "{}")
        + &block_stop(0)
        + &text_start(1)
        + &text_delta(1, "ok")
        + &block_stop(1)
        + &message_delta("end_turn", Value::Null)
        + &message_stop();
    assert_eq!(
        response_events(ProviderResponse::mock_sse(body)).await,
        [
            Ok(StreamEvent::TextDelta("ok".into())),
            Ok(StreamEvent::Done(StopReason::EndTurn))
        ]
    );
}

#[tokio::test]
async fn incomplete_message_never_publishes_tools_or_done() {
    let pending = message_start(Value::Null)
        + &tool_start(0, "call", "echo")
        + &input_json_delta(0, r#"{"text":"ok"}"#);
    for body in [
        pending.clone() + &block_stop(0) + &message_stop(),
        pending.clone() + &message_delta("tool_use", Value::Null) + &message_stop(),
        pending + &block_stop(0) + &message_delta("tool_use", Value::Null) + "data: [DONE]\n\n",
        message_delta("end_turn", Value::Null) + &message_stop(),
    ] {
        let events = response_events(ProviderResponse::mock_sse(body)).await;
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Err(ProviderError::Network(_))));
    }
}

#[tokio::test]
async fn truncated_json_keeps_only_complete_tool_inputs() {
    let events = response_events(ProviderResponse::mock_json(
        200,
        json!({
            "content":[
                {"type":"tool_use","id":"complete","name":"echo","input":{"text":"ok"}},
                {"type":"tool_use","id":"empty","name":"echo","input":{}}
            ], "stop_reason":"max_tokens"
        }),
    ))
    .await;
    assert_eq!(
        events,
        [
            Ok(StreamEvent::ToolCall(ToolCall {
                id: "complete".into(),
                name: "echo".into(),
                args: json!({"text":"ok"}),
                provider_state: None,
            })),
            Ok(StreamEvent::Done(StopReason::MaxTokens))
        ]
    );
}

#[tokio::test]
async fn catalog_searches_later_anthropic_pages_and_keeps_cursor_in_its_parameter() {
    use wiremock::matchers::{query_param, query_param_is_missing};
    let server = WiremockMockServer::start().await;
    let cursor = "opaque/next+page=2";
    let entries: Vec<_> = (0..12)
        .map(|index| json!({"id":format!("other-{index}")}))
        .collect();
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(query_param_is_missing("after_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data":entries, "has_more":true, "last_id":cursor
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET")).and(path("/v1/models")).and(query_param("after_id", cursor))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data":[{"id":"other-0"},{"id":"claude-later","max_input_tokens":32000}], "has_more":false
        }))).expect(1).mount(&server).await;
    let provider = AnthropicProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &StaticKeySource::new(TEST_KEY),
    )
    .unwrap();
    let catalog = provider.model_catalog().await.unwrap();
    let initial = catalog.search("");
    assert_eq!(initial.len(), 8);
    assert_eq!(initial[0].id, "claude-later");
    assert_eq!(initial[0].context_window, Some(32000));
    assert_eq!(catalog.search("OTHER-0").len(), 1);
    assert!(!catalog.is_partial());
}

#[tokio::test]
async fn models_prefer_reported_input_window_and_limit_the_first_page() {
    let mut models: Vec<_> = (0..10)
        .map(|i| json!({"id":format!("other-{i}")}))
        .collect();
    models.push(json!({"id":"claude-sonnet-4-6","max_input_tokens":54321}));
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_json(
            200,
            json!({"data":models,"has_more":true,"last_id":"other-9"}),
        ),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(30));
    let list = provider.list_models().await.unwrap();
    assert_eq!(list.len(), 8);
    assert_eq!(list[0].id, "claude-sonnet-4-6");
    assert_eq!(list[0].context_window, Some(54321));
    assert_eq!(transport.requests().len(), 1);
}

#[tokio::test]
async fn quota_and_unknown_stream_errors_do_not_request_retries() {
    for kind in ["invalid_request_error", "rate_limit_error", "unknown_error"] {
        let quota = kind != "unknown_error";
        let message = if quota {
            "insufficient quota"
        } else {
            "unknown failure"
        };
        let body = sse_event(
            "error",
            json!({"type":"error","error":{"type":kind,"message":message}}),
        );
        let events = response_events(ProviderResponse::mock_sse(body)).await;
        if quota {
            assert!(matches!(
                events.as_slice(),
                [Err(ProviderError::InsufficientBalance)]
            ));
        } else {
            assert!(matches!(
                events.as_slice(),
                [Err(ProviderError::Network(_))]
            ));
        }
    }
}

#[tokio::test]
async fn a_started_message_without_usage_cannot_be_retried() {
    let body = message_start(Value::Null)
        + &sse_event(
            "error",
            json!({
                "type":"error", "error":{"type":"overloaded_error","message":"busy"}
            }),
        );
    let events = response_events(ProviderResponse::mock_sse(body)).await;
    assert!(matches!(
        events.as_slice(),
        [Err(ProviderError::Network(_))]
    ));
}

#[tokio::test]
async fn model_list_keeps_auth_status_when_the_error_body_breaks() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        for line in BufReader::new(&socket).lines() {
            if line.unwrap().is_empty() {
                break;
            }
        }
        socket.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort").unwrap();
    });
    let provider = AnthropicProvider::connect_with_source(
        config(url, Duration::from_secs(5)),
        &StaticKeySource::new(TEST_KEY),
    )
    .unwrap();
    let result = provider.list_models().await;
    server.join().unwrap();
    assert!(matches!(result, Err(ProviderError::InvalidKey)));
}

#[tokio::test]
async fn malformed_tool_input_stays_invalid_locally_and_can_be_sent_back_with_the_error() {
    let body = message_start(Value::Null)
        + &tool_start(0, "bad", "echo")
        + &input_json_delta(0, "{")
        + &block_stop(0)
        + &message_delta("tool_use", Value::Null)
        + &message_stop();
    let events = response_events(ProviderResponse::mock_sse(body)).await;
    let call = ToolCall {
        id: "bad".into(),
        name: "echo".into(),
        args: Value::Null,
        provider_state: None,
    };
    assert_eq!(
        events,
        [
            Ok(StreamEvent::ToolCall(call.clone())),
            Ok(StreamEvent::Done(StopReason::ToolUse)),
        ]
    );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_json(
            200,
            json!({"content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn"}),
        ),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let mut request = chat_request_with_echo("claude-sonnet-4-6");
    request.messages.push(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(call.clone())],
        interrupted: false,
    });
    request.messages.push(Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: call.id.clone(),
            content: "invalid_arguments".into(),
            is_error: true,
        }],
        interrupted: false,
    });
    let _events = collect(provider.stream(request).await.unwrap()).await;
    let sent = transport.requests()[0].body_json();
    assert!(sent["messages"][1]["content"][0]["input"].is_object());
    assert_eq!(sent["messages"][2]["content"][0]["tool_use_id"], "bad");
    assert_eq!(sent["messages"][2]["content"][0]["is_error"], true);
}
