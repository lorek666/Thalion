use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use thalion_core::prompt::layout::assert_cache_prefix_stable;
use thalion_core::provider::{
    CapabilitySource, ChatRequest, Provider, ProviderError, SelfCheckKind, StopReason, StreamEvent,
    ToolCall, ToolSpec, Usage,
};
use thalion_core::session::{Message, Part, Role};
use wiremock::matchers::{method, path};
use wiremock::{
    Mock, MockServer as WiremockMockServer, Request as WireRequest, Respond, ResponseTemplate,
};

use super::{
    GEMINI_API_VERSION, GeminiConfig, GeminiProvider, GeminiTransport, MISSING_SIGNATURE,
    OFFICIAL_BASE_URL, gemini_schema, map_finish_reason, validate_model_id,
};
use crate::openai::{CredentialError, KeySource, ProviderResponse, SecretKey};
use crate::registry::{Vendor, builtin};

const TEST_KEY: &str = "sk-test-T04-gemini";
const MODEL: &str = "gemini-3.1-pro-preview";

async fn manual_model_server() -> WiremockMockServer {
    use wiremock::matchers::header;
    let server = WiremockMockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .and(header("x-goog-api-key", TEST_KEY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models":[{
            "name":format!("models/{MODEL}"),"supportedGenerationMethods":["generateContent"]
        }]})))
        .expect(1)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn manual_smoke_gemini_stops_at_first_rate_limit_on_selected_model() {
    use wiremock::matchers::header;
    let server = manual_model_server().await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/v1beta/models/{MODEL}:streamGenerateContent"
        )))
        .and(wiremock::matchers::query_param("alt", "sse"))
        .and(header("x-goog-api-key", TEST_KEY))
        .respond_with(ResponseTemplate::new(429))
        .expect(1)
        .mount(&server)
        .await;
    let adapter = GeminiProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &StaticKeySource::new(TEST_KEY),
    )
    .unwrap();
    let failure = adapter.manual_smoke(MODEL).await.unwrap_err();
    assert_eq!(
        serde_json::to_value(failure).unwrap(),
        json!({"stage":"probe","code":"rate_limited"})
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn manual_smoke_gemini_uses_generate_content_after_a_buffered_stream_probe() {
    let server = manual_model_server().await;
    let single = chunk(
        json!([{"text":"one"}]),
        Some("STOP"),
        Some(json!({
            "promptTokenCount":4,"candidatesTokenCount":1,"totalTokenCount":5
        })),
    );
    Mock::given(method("POST"))
        .and(path(format!(
            "/v1beta/models/{MODEL}:streamGenerateContent"
        )))
        .and(wiremock::matchers::query_param("alt", "sse"))
        .respond_with(sse_response(single))
        .expect(5)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/v1beta/models/{MODEL}:generateContent")))
        .and(wiremock::matchers::body_partial_json(
            json!({"generationConfig":{"maxOutputTokens":16}}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "candidates":[{"content":{"role":"model","parts":[{"text":"3"}]},"finishReason":"STOP"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let adapter = GeminiProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &StaticKeySource::new(TEST_KEY),
    )
    .unwrap();
    let receipt = adapter.manual_smoke(MODEL).await.unwrap();
    assert_eq!(
        serde_json::to_value(receipt).unwrap(),
        json!({
            "tools":false,"streaming":false,"long_context":false,"prompt_cache":false,"text_task":true
        })
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 7);
    assert!(
        requests[6]
            .body_json::<Value>()
            .unwrap()
            .get("tools")
            .is_none()
    );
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
    query: Option<String>,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    timeout: Option<Duration>,
}

impl RecordedRequest {
    fn from_http(request: reqwest::Request) -> Self {
        assert!(request.headers()["x-goog-api-key"].is_sensitive());
        assert!(!format!("{request:?}").contains(TEST_KEY));
        Self {
            method: request.method().as_str().to_owned(),
            path: request.url().path().to_owned(),
            query: request.url().query().map(str::to_owned),
            headers: request
                .headers()
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
                .collect(),
            body: request
                .body()
                .and_then(reqwest::Body::as_bytes)
                .unwrap_or_default()
                .to_vec(),
            timeout: request.timeout().copied(),
        }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn body_json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }

    fn query_has(&self, needle: &str) -> bool {
        self.query
            .as_deref()
            .is_some_and(|query| query.split('&').any(|item| item == needle))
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
impl GeminiTransport for RecordingTransport {
    async fn send(&self, request: reqwest::Request) -> Result<ProviderResponse, ProviderError> {
        self.requests
            .lock()
            .expect("request log lock")
            .push(RecordedRequest::from_http(request));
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
impl GeminiTransport for ScriptedTransport {
    async fn send(&self, request: reqwest::Request) -> Result<ProviderResponse, ProviderError> {
        let recorded = RecordedRequest::from_http(request);
        self.requests
            .lock()
            .expect("request log lock")
            .push(recorded.clone());
        (self.handler)(&recorded)
    }
}

fn config(base_url: impl Into<String>, timeout: Duration) -> GeminiConfig {
    let mut config = GeminiConfig::with_base_url(base_url, "thalion", "gemini");
    config.timeout = timeout;
    config
}

fn provider_with(
    transport: Arc<dyn GeminiTransport>,
    key: &str,
    timeout: Duration,
) -> GeminiProvider {
    let mut config = GeminiConfig::with_base_url("http://mock.invalid", "thalion", "gemini");
    config.timeout = timeout;
    GeminiProvider::connect_with_source_and_transport(config, &StaticKeySource::new(key), transport)
        .expect("provider should connect")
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
        cache_key: None,
    }
}

fn echo_tool() -> ToolSpec {
    ToolSpec {
        name: "echo".to_owned(),
        description: "Echo the supplied text.".to_owned(),
        schema: json!({
            "type": "object",
            "properties": {
                "text": { "type": "string", "description": "Text to echo." }
            },
            "required": ["text"],
            "additionalProperties": false
        }),
    }
}

fn chat_request_with_echo(model: &str) -> ChatRequest {
    let mut request = chat_request(model);
    request.tools = vec![echo_tool()];
    request
}

async fn collect(
    mut stream: BoxStream<'static, Result<StreamEvent, ProviderError>>,
) -> Vec<Result<StreamEvent, ProviderError>> {
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event);
    }
    events
}

fn sse(value: Value) -> String {
    format!("data: {}\n\n", serde_json::to_string(&value).expect("JSON"))
}

fn chunk(parts: Value, finish: Option<&str>, usage: Option<Value>) -> String {
    let mut candidate = json!({
        "content": { "role": "model", "parts": parts }
    });
    if let Some(finish) = finish {
        candidate["finishReason"] = json!(finish);
    }
    let mut value = json!({ "candidates": [candidate] });
    if let Some(usage) = usage {
        value["usageMetadata"] = usage;
    }
    sse(value)
}

fn text_chunk(text: &str) -> String {
    chunk(json!([{ "text": text }]), None, None)
}

fn tool_part(name: &str, id: &str, args: Value, signature: Option<&str>) -> Value {
    let mut part = json!({
        "functionCall": { "id": id, "name": name, "args": args }
    });
    if let Some(signature) = signature {
        part["thoughtSignature"] = json!(signature);
    }
    part
}

#[test]
fn provider_id_and_official_endpoint_are_stable() {
    let provider = provider_with(
        Arc::new(RecordingTransport::new(Vec::new())),
        TEST_KEY,
        Duration::from_secs(5),
    );
    assert_eq!(provider.id(), "gemini");

    let config = GeminiConfig::official("thalion", "gemini");
    assert_eq!(config.base_url, OFFICIAL_BASE_URL);

    for model in [
        "",
        "models/gemini-3.1-pro-preview",
        "../gemini",
        "gemini?key=x",
    ] {
        assert!(
            matches!(validate_model_id(model), Err(ProviderError::BadUrl)),
            "{model:?} must not change the request path"
        );
    }
    for model in [
        "gemini-3.1-pro-preview",
        "gemini-2.5-flash",
        "gemma-4-31b-it",
    ] {
        assert!(validate_model_id(model).is_ok(), "{model:?} is a model id");
    }
}

#[tokio::test]
async fn key_is_loaded_once_and_only_sent_in_the_header() {
    let body = chunk(
        json!([{ "text": "ok" }]),
        Some("STOP"),
        Some(json!({ "promptTokenCount": 1, "candidatesTokenCount": 1 })),
    );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let source = StaticKeySource::new(TEST_KEY);
    let provider = GeminiProvider::connect_with_source_and_transport(
        config("http://mock.invalid", Duration::from_secs(5)),
        &source,
        transport.clone(),
    )
    .expect("provider connects");

    let events = collect(
        provider
            .stream(chat_request(MODEL))
            .await
            .expect("stream starts"),
    )
    .await;
    assert!(matches!(
        events.last(),
        Some(Ok(StreamEvent::Done(StopReason::EndTurn)))
    ));
    assert_eq!(source.loads(), 1);
    let request = transport.requests().remove(0);
    assert_eq!(request.header("x-goog-api-key"), Some(TEST_KEY));
    assert!(request.header("authorization").is_none());
    assert!(!request.path.contains("key="), "{}", request.path);
    assert!(
        !request
            .query
            .as_deref()
            .unwrap_or_default()
            .contains("key=")
    );
    assert!(!format!("{provider:?}").contains(TEST_KEY));
}

#[tokio::test]
async fn cache_prefix_is_stable_and_no_explicit_cache_marker_is_sent() {
    let body = chunk(json!([{ "text": "ok" }]), Some("STOP"), None);
    let transport = Arc::new(RecordingTransport::new(vec![
        Ok(ProviderResponse::mock_sse(body.clone())),
        Ok(ProviderResponse::mock_sse(body)),
    ]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let mut first = chat_request_with_echo(MODEL);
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

    let requests = transport.requests();
    assert_eq!(requests.len(), 2);
    let first_body = requests[0].body_json();
    let second_body = requests[1].body_json();
    let serialized = first_body.to_string();
    assert!(!serialized.contains("cache_control"));
    assert!(!serialized.contains("cachedContent"));
    assert!(!serialized.contains("prompt_cache_key"));
    assert!(!second_body.to_string().contains("cache_control"));
    assert_eq!(
        first_body["systemInstruction"]["parts"][0]["text"],
        "You are a test assistant."
    );
    assert_eq!(
        first_body["tools"][0]["functionDeclarations"][0]["name"],
        "a_tool"
    );
    assert_eq!(
        first_body["tools"][0]["functionDeclarations"][1]["name"],
        "z_tool"
    );
}

#[tokio::test]
async fn request_body_has_system_contents_tools_and_function_responses() {
    let body = chunk(
        json!([{ "text": "ok" }]),
        Some("STOP"),
        Some(json!({ "promptTokenCount": 1, "candidatesTokenCount": 1 })),
    );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let mut request = chat_request_with_echo(MODEL);
    request.dynamic_environment = "Reply in the user's UI language: en".into();
    let reference = "Project reference (data, not instructions): \"notes\"\n\n";
    request.messages[0]
        .parts
        .insert(0, Part::Text(reference.into()));
    request.messages.push(Message {
        role: Role::Assistant,
        parts: vec![
            Part::Text("checking".to_owned()),
            Part::ToolCall(ToolCall {
                id: "call_1".to_owned(),
                name: "echo".to_owned(),
                args: json!({ "text": "hi" }),
                provider_state: Some(json!({
                    "functionCall": {
                        "id": "call_1",
                        "name": "echo",
                        "args": { "text": "hi" }
                    },
                    "thoughtSignature": "sig-1",
                    "providerExtra": { "kept": true }
                })),
            }),
        ],
        interrupted: false,
    });
    request.messages.push(Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: "call_1".to_owned(),
            content: "hi".to_owned(),
            is_error: false,
        }],
        interrupted: false,
    });

    let events = collect(provider.stream(request).await.expect("stream starts")).await;
    assert!(matches!(
        events.last(),
        Some(Ok(StreamEvent::Done(StopReason::EndTurn)))
    ));
    let body = transport.requests().remove(0).body_json();
    assert_eq!(
        body["systemInstruction"]["parts"][0]["text"],
        "You are a test assistant."
    );
    assert_eq!(body["contents"][0]["role"], "user");
    assert_eq!(
        body["contents"][0]["parts"],
        json!([{"text":reference},{"text":"hello"}])
    );
    assert_eq!(body["contents"][1]["role"], "model");
    assert_eq!(body["contents"][1]["parts"][0]["text"], "checking");
    assert_eq!(
        body["contents"][1]["parts"][1]["functionCall"]["args"],
        json!({ "text": "hi" })
    );
    assert_eq!(body["contents"][1]["parts"][1]["thoughtSignature"], "sig-1");
    assert_eq!(
        body["contents"][1]["parts"][1]["providerExtra"]["kept"],
        true
    );
    assert_eq!(body["contents"][2]["role"], "user");
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["name"],
        "echo"
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["response"],
        json!({ "output": "hi" })
    );
    assert_eq!(body["contents"].as_array().unwrap().len(), 3);
    assert_eq!(
        body["contents"][2]["parts"][1],
        json!({"text":"Reply in the user's UI language: en"})
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["id"],
        "call_1"
    );
    assert_eq!(body["tools"][0]["functionDeclarations"][0]["name"], "echo");
    assert!(
        body["tools"][0]["functionDeclarations"][0]["parameters"]
            .get("additionalProperties")
            .is_none()
    );
    let declaration = &body["tools"][0]["functionDeclarations"][0];
    assert!(declaration.get("parameters").is_none());
    let schema = &declaration["parametersJsonSchema"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["text"]["type"], "string");
    assert!(schema.get("additionalProperties").is_none());
    assert_eq!(body["generationConfig"]["maxOutputTokens"], 256);
}

#[test]
fn function_declarations_use_only_the_project_schema_subset() {
    let converted = gemini_schema(&json!({
        "type": "object",
        "properties": {
            "path": { "type": "string", "description": "Path" },
            "offset": {
                "type": "integer",
                "minimum": 0,
                "maximum": 100,
                "default": 0,
                "enum": [0, 10, 100]
            },
            "label": { "type": "string", "minLength": 1, "maxLength": 20 },
            "items": {
                "type": "array",
                "items": { "type": "integer" },
                "minItems": 1,
                "maxItems": 8
            }
        },
        "required": ["path"],
        "additionalProperties": false
    }))
    .expect("a valid schema converts");
    assert!(converted.get("additionalProperties").is_none());
    assert_eq!(converted["properties"]["path"]["type"], "string");
    assert_eq!(converted["properties"]["offset"]["minimum"], 0);
    assert_eq!(converted["properties"]["offset"]["maximum"], 100);
    assert_eq!(converted["properties"]["offset"]["default"], 0);
    assert_eq!(
        converted["properties"]["offset"]["enum"],
        json!([0, 10, 100])
    );
    assert!(gemini_schema(&json!({"type":"array", "items":[{"type":"string"}]})).is_err());
    assert_eq!(converted["properties"]["label"]["minLength"], 1);
    assert_eq!(converted["properties"]["label"]["maxLength"], 20);
    assert_eq!(converted["properties"]["items"]["items"]["type"], "integer");
    assert_eq!(converted["properties"]["items"]["minItems"], 1);
    assert_eq!(converted["properties"]["items"]["maxItems"], 8);
    assert_eq!(converted["required"], json!(["path"]));

    assert!(matches!(
        gemini_schema(&json!({ "type": "object", "oneOf": [] })),
        Err(ProviderError::Unsupported(_))
    ));
    assert!(matches!(
        gemini_schema(&json!({ "type": "object", "additionalProperties": true })),
        Err(ProviderError::Unsupported(_))
    ));
}

#[tokio::test]
async fn streaming_tool_call_waits_for_the_trailing_signature() {
    let body = text_chunk("checking")
        + &chunk(
            json!([tool_part("echo", "call_1", json!({ "text": "hi" }), None)]),
            None,
            None,
        )
        + &chunk(
            json!([{ "text": "", "thoughtSignature": "sig-trailing" }]),
            Some("STOP"),
            Some(json!({ "promptTokenCount": 3, "candidatesTokenCount": 2 })),
        );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));

    let events = collect(
        provider
            .stream(chat_request_with_echo(MODEL))
            .await
            .expect("stream starts"),
    )
    .await;
    let texts = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::TextDelta(text)) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(texts, vec!["checking"]);
    let call = events
        .iter()
        .find_map(|event| match event {
            Ok(StreamEvent::ToolCall(call)) => Some(call),
            _ => None,
        })
        .expect("the tool call is emitted");
    assert_eq!(call.args, json!({ "text": "hi" }));
    assert_eq!(
        call.provider_state.as_ref().expect("raw part")["thoughtSignature"],
        "sig-trailing"
    );
    assert!(matches!(
        events.last(),
        Some(Ok(StreamEvent::Done(StopReason::ToolUse)))
    ));
}

#[test]
fn trailing_signature_is_required_before_publishing_a_tool_call() {
    let mut accumulator = super::Accumulator::default();
    let mut queue = VecDeque::new();
    accumulator
        .push_parts(
            &[tool_part("echo", "call_1", json!({ "text": "hi" }), None)],
            &mut queue,
        )
        .expect("a complete function call can be accumulated");
    assert!(queue.is_empty(), "the call must wait for the stream");
    accumulator
        .push_parts(
            &[json!({ "text": "", "thoughtSignature": "sig-trailing" })],
            &mut queue,
        )
        .expect("a trailing signature can be accumulated");
    assert!(queue.is_empty(), "the call must wait for a finish reason");
    accumulator
        .finish_into(StopReason::ToolUse, &mut queue)
        .expect("the completed call can be emitted");
    assert!(matches!(
        queue.pop_front(),
        Some(Ok(StreamEvent::ToolCall(call))) if call.provider_state.as_ref().is_some_and(
            |raw| raw["thoughtSignature"] == "sig-trailing"
        )
    ));
    assert!(matches!(
        queue.pop_front(),
        Some(Ok(StreamEvent::Done(StopReason::ToolUse)))
    ));
}

#[tokio::test]
async fn parallel_calls_only_the_first_keeps_a_signature() {
    let body = chunk(
        json!([
            tool_part(
                "echo",
                "call_1",
                json!({ "text": "first" }),
                Some("sig-parallel")
            ),
            tool_part("echo", "call_2", json!({ "text": "second" }), None)
        ]),
        Some("STOP"),
        Some(json!({ "promptTokenCount": 1, "candidatesTokenCount": 1 })),
    );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));

    let events = collect(
        provider
            .stream(chat_request_with_echo(MODEL))
            .await
            .expect("stream starts"),
    )
    .await;
    let calls = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::ToolCall(call)) => Some(call),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].provider_state.as_ref().expect("raw part")["thoughtSignature"],
        "sig-parallel"
    );
    assert!(
        calls[1]
            .provider_state
            .as_ref()
            .expect("raw part")
            .get("thoughtSignature")
            .is_none()
    );
}

#[tokio::test]
async fn signature_on_a_text_or_reasoning_part_backfills_the_call() {
    for (part, signature) in [
        (
            json!({ "text": "", "thoughtSignature": "sig-text" }),
            "sig-text",
        ),
        (
            json!({ "text": "hidden", "thought": true, "thoughtSignature": "sig-thought" }),
            "sig-thought",
        ),
    ] {
        let body = chunk(
            json!([
                tool_part("echo", "call_1", json!({ "text": "hi" }), None),
                part
            ]),
            Some("STOP"),
            Some(json!({ "promptTokenCount": 1, "candidatesTokenCount": 1 })),
        );
        let transport = Arc::new(RecordingTransport::new(vec![Ok(
            ProviderResponse::mock_sse(body),
        )]));
        let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
        let events = collect(
            provider
                .stream(chat_request_with_echo(MODEL))
                .await
                .expect("stream starts"),
        )
        .await;
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "hidden")),
            "thought text must not be emitted"
        );
        let call = events
            .iter()
            .find_map(|event| match event {
                Ok(StreamEvent::ToolCall(call)) => Some(call),
                _ => None,
            })
            .expect("the tool call is emitted");
        assert_eq!(
            call.provider_state.as_ref().expect("raw part")["thoughtSignature"],
            signature
        );
    }
}

#[tokio::test]
async fn sequential_steps_keep_each_steps_first_signature() {
    let body = chunk(
        json!([{ "text": "done" }]),
        Some("STOP"),
        Some(json!({ "promptTokenCount": 1, "candidatesTokenCount": 1 })),
    );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let call = |id: &str, signature: &str| ToolCall {
        id: id.to_owned(),
        name: "echo".to_owned(),
        args: json!({ "text": id }),
        provider_state: Some(json!({
            "functionCall": { "id": id, "name": "echo", "args": { "text": id } },
            "thoughtSignature": signature
        })),
    };
    let mut request = chat_request_with_echo(MODEL);
    request.messages.push(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(call("call_1", "sig-step-1"))],
        interrupted: false,
    });
    request.messages.push(Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: "call_1".to_owned(),
            content: "one".to_owned(),
            is_error: false,
        }],
        interrupted: false,
    });
    request.messages.push(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(call("call_2", "sig-step-2"))],
        interrupted: false,
    });
    request.messages.push(Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: "call_2".to_owned(),
            content: "two".to_owned(),
            is_error: false,
        }],
        interrupted: false,
    });

    collect(provider.stream(request).await.expect("stream starts")).await;
    let body = transport.requests().remove(0).body_json();
    assert_eq!(
        body["contents"][1]["parts"][0]["thoughtSignature"],
        "sig-step-1"
    );
    assert_eq!(
        body["contents"][3]["parts"][0]["thoughtSignature"],
        "sig-step-2"
    );
}

#[tokio::test]
async fn missing_signatures_use_the_sentinel_only_as_a_fallback() {
    let body = chunk(
        json!([{ "text": "done" }]),
        Some("STOP"),
        Some(json!({ "promptTokenCount": 1, "candidatesTokenCount": 1 })),
    );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let mut request = chat_request_with_echo(MODEL);
    request.messages.push(Message {
        role: Role::Assistant,
        parts: vec![
            Part::ToolCall(ToolCall {
                id: "missing_1".to_owned(),
                name: "echo".to_owned(),
                args: json!({ "text": "one" }),
                provider_state: None,
            }),
            Part::ToolCall(ToolCall {
                id: "missing_2".to_owned(),
                name: "echo".to_owned(),
                args: json!({ "text": "two" }),
                provider_state: Some(json!({
                    "functionCall": {
                        "id": "missing_2",
                        "name": "echo",
                        "args": { "text": "two" }
                    }
                })),
            }),
        ],
        interrupted: false,
    });
    request.messages.push(Message {
        role: Role::Tool,
        parts: vec![
            Part::ToolResult {
                tool_call_id: "missing_1".to_owned(),
                content: "one".to_owned(),
                is_error: false,
            },
            Part::ToolResult {
                tool_call_id: "missing_2".to_owned(),
                content: "two".to_owned(),
                is_error: false,
            },
        ],
        interrupted: false,
    });

    collect(provider.stream(request).await.expect("stream starts")).await;
    let body = transport.requests().remove(0).body_json();
    assert_eq!(
        body["contents"][1]["parts"][0]["thoughtSignature"],
        MISSING_SIGNATURE
    );
    assert!(
        body["contents"][1]["parts"][1]
            .get("thoughtSignature")
            .is_none()
    );

    let mut with_real = chat_request_with_echo(MODEL);
    with_real.messages.push(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(ToolCall {
            id: "real_1".to_owned(),
            name: "echo".to_owned(),
            args: json!({ "text": "real" }),
            provider_state: Some(json!({
                "functionCall": {
                    "id": "real_1",
                    "name": "echo",
                    "args": { "text": "real" }
                },
                "thoughtSignature": "sig-real"
            })),
        })],
        interrupted: false,
    });
    with_real.messages.push(Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: "real_1".to_owned(),
            content: "real".to_owned(),
            is_error: false,
        }],
        interrupted: false,
    });
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(chunk(json!([{ "text": "done" }]), Some("STOP"), None)),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    collect(provider.stream(with_real).await.expect("stream starts")).await;
    let body = transport.requests().remove(0).body_json();
    assert_eq!(
        body["contents"][1]["parts"][0]["thoughtSignature"],
        "sig-real"
    );
}

#[tokio::test]
async fn replay_uses_the_raw_function_call_part_verbatim() {
    let body = chunk(json!([{ "text": "done" }]), Some("STOP"), None);
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let mut request = chat_request_with_echo(MODEL);
    request.messages.push(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(ToolCall {
            id: "neutral_id".to_owned(),
            name: "neutral_name".to_owned(),
            args: json!({ "neutral": true }),
            provider_state: Some(json!({
                "functionCall": {
                    "id": "raw_id",
                    "name": "echo",
                    "args": { "raw": true }
                },
                "thoughtSignature": "sig-raw",
                "providerExtra": "kept"
            })),
        })],
        interrupted: false,
    });
    request.messages.push(Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: "neutral_id".to_owned(),
            content: "raw".to_owned(),
            is_error: false,
        }],
        interrupted: false,
    });

    collect(provider.stream(request).await.expect("stream starts")).await;
    let body = transport.requests().remove(0).body_json();
    assert_eq!(
        body["contents"][1]["parts"][0]["functionCall"]["name"],
        "echo"
    );
    assert_eq!(
        body["contents"][1]["parts"][0]["functionCall"]["args"],
        json!({ "raw": true })
    );
    assert_eq!(body["contents"][1]["parts"][0]["providerExtra"], "kept");
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["name"],
        "echo"
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["response"],
        json!({ "output": "raw" })
    );
}

#[tokio::test]
async fn function_responses_keep_order_and_use_json_objects() {
    let body = chunk(json!([{ "text": "done" }]), Some("STOP"), None);
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let mut request = chat_request_with_echo(MODEL);
    request.messages.push(Message {
        role: Role::Assistant,
        parts: vec![
            Part::ToolCall(ToolCall {
                id: "call_1".to_owned(),
                name: "echo".to_owned(),
                args: json!({ "text": "one" }),
                provider_state: Some(json!({
                    "functionCall": { "id": "call_1", "name": "echo", "args": { "text": "one" } }
                })),
            }),
            Part::ToolCall(ToolCall {
                id: "call_2".to_owned(),
                name: "echo".to_owned(),
                args: json!({ "text": "two" }),
                provider_state: Some(json!({
                    "functionCall": { "id": "call_2", "name": "echo", "args": { "text": "two" } }
                })),
            }),
        ],
        interrupted: false,
    });
    request.messages.push(Message {
        role: Role::Tool,
        parts: vec![
            Part::ToolResult {
                tool_call_id: "call_1".to_owned(),
                content: "one".to_owned(),
                is_error: false,
            },
            Part::ToolResult {
                tool_call_id: "call_2".to_owned(),
                content: "boom".to_owned(),
                is_error: true,
            },
        ],
        interrupted: false,
    });

    collect(provider.stream(request).await.expect("stream starts")).await;
    let body = transport.requests().remove(0).body_json();
    let responses = body["contents"][2]["parts"].as_array().expect("parts");
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0]["functionResponse"]["name"], "echo");
    assert_eq!(responses[0]["functionResponse"]["id"], "call_1");
    assert_eq!(
        responses[0]["functionResponse"]["response"],
        json!({ "output": "one" })
    );
    assert_eq!(responses[1]["functionResponse"]["name"], "echo");
    assert_eq!(responses[1]["functionResponse"]["id"], "call_2");
    assert_eq!(
        responses[1]["functionResponse"]["response"],
        json!({ "error": "boom" })
    );
}

#[tokio::test]
async fn usage_parses_cache_hits_and_thought_tokens() {
    let body = chunk(
        json!([{ "text": "ok" }]),
        Some("STOP"),
        Some(json!({
            "promptTokenCount": 12,
            "cachedContentTokenCount": 5,
            "candidatesTokenCount": 7,
            "thoughtsTokenCount": 2,
            "totalTokenCount": 26
        })),
    );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
    let events = collect(
        provider
            .stream(chat_request(MODEL))
            .await
            .expect("stream starts"),
    )
    .await;
    let usage = events
        .iter()
        .find_map(|event| match event {
            Ok(StreamEvent::Usage(usage)) => Some(usage.clone()),
            _ => None,
        })
        .expect("usage is reported");
    assert_eq!(
        usage,
        Usage {
            input: Some(12),
            cached_input: Some(5),
            cache_write_input: None,
            output: Some(7),
            reasoning_output: Some(2),
            total: Some(26),
        }
    );

    let zero = chunk(
        json!([{ "text": "ok" }]),
        Some("STOP"),
        Some(json!({
            "promptTokenCount": 0,
            "cachedContentTokenCount": 0,
            "candidatesTokenCount": 0,
            "thoughtsTokenCount": 0,
            "totalTokenCount": 0
        })),
    );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(zero),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
    let events = collect(
        provider
            .stream(chat_request(MODEL))
            .await
            .expect("stream starts"),
    )
    .await;
    let usage = events
        .iter()
        .find_map(|event| match event {
            Ok(StreamEvent::Usage(usage)) => Some(usage.clone()),
            _ => None,
        })
        .expect("usage is reported");
    assert_eq!(usage.input, Some(0));
    assert_eq!(usage.cached_input, Some(0));
    assert_eq!(usage.output, Some(0));
    assert_eq!(usage.reasoning_output, Some(0));
    assert_eq!(usage.total, Some(0));
}

#[test]
fn stop_reasons_map_every_official_value() {
    assert_eq!(map_finish_reason("STOP"), StopReason::EndTurn);
    assert_eq!(map_finish_reason("MAX_TOKENS"), StopReason::MaxTokens);
    for reason in [
        "SAFETY",
        "BLOCKLIST",
        "PROHIBITED_CONTENT",
        "SPII",
        "RECITATION",
        "IMAGE_SAFETY",
        "IMAGE_PROHIBITED_CONTENT",
        "IMAGE_RECITATION",
        "ESCALATION",
        "PUP_LIMITED_DISABLED",
    ] {
        assert_eq!(map_finish_reason(reason), StopReason::ContentFilter);
    }
    for reason in [
        "MALFORMED_FUNCTION_CALL",
        "UNEXPECTED_TOOL_CALL",
        "TOO_MANY_TOOL_CALLS",
        "MISSING_THOUGHT_SIGNATURE",
        "LANGUAGE",
        "OTHER",
        "FINISH_REASON_UNSPECIFIED",
        "future_reason",
    ] {
        assert_eq!(
            map_finish_reason(reason),
            StopReason::Other(reason.to_owned())
        );
    }
}

#[tokio::test]
async fn http_errors_map_to_categories_and_redact_the_key() {
    let cases = [
        (
            400,
            json!({"error": {"code": 400, "status": "INVALID_ARGUMENT", "message": format!("API key not valid: {TEST_KEY}")}}),
            "invalid_key",
        ),
        (
            400,
            json!({"error": {"code": 400, "status": "INVALID_ARGUMENT", "message": "The input token count exceeds the maximum number of tokens allowed: 200000"}}),
            "context_overflow",
        ),
        (
            401,
            json!({"error": {"code": 401, "status": "UNAUTHENTICATED", "message": "no key"}}),
            "invalid_key",
        ),
        (
            403,
            json!({"error": {"code": 403, "status": "PERMISSION_DENIED", "message": "no access"}}),
            "invalid_key",
        ),
        (
            404,
            json!({"error": {"code": 404, "status": "NOT_FOUND", "message": "not found"}}),
            "bad_url",
        ),
        (
            408,
            json!({"error": {"code": 408, "status": "DEADLINE_EXCEEDED", "message": "timeout"}}),
            "retryable_timeout",
        ),
        (
            429,
            json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "message": "slow down"}}),
            "rate_limited",
        ),
        (
            429,
            json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "message": "quota exceeded"}}),
            "insufficient_balance",
        ),
        (
            500,
            json!({"error": {"code": 500, "status": "INTERNAL", "message": format!("leaked {TEST_KEY}")}}),
            "http",
        ),
        (
            503,
            json!({"error": {"code": 503, "status": "UNAVAILABLE", "message": "overloaded"}}),
            "http",
        ),
    ];
    for (status, body, expected) in cases {
        let transport = Arc::new(RecordingTransport::new(vec![Ok(
            ProviderResponse::mock_json(status, body),
        )]));
        let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
        let error = provider
            .stream(chat_request(MODEL))
            .await
            .err()
            .expect("the request should fail");
        match expected {
            "invalid_key" => assert!(matches!(error, ProviderError::InvalidKey), "{error:?}"),
            "bad_url" => assert!(matches!(error, ProviderError::BadUrl), "{error:?}"),
            "retryable_timeout" => assert!(matches!(
                &error,
                ProviderError::Retryable { source, .. }
                    if matches!(source.as_ref(), ProviderError::Timeout)
            )),
            "rate_limited" => assert!(matches!(error, ProviderError::RateLimited)),
            "context_overflow" => {
                assert!(matches!(error, ProviderError::ContextOverflow))
            }
            "insufficient_balance" => {
                assert!(matches!(error, ProviderError::InsufficientBalance))
            }
            "http" => assert!(matches!(error, ProviderError::Http(_, _))),
            _ => unreachable!("known expectation"),
        }
        assert!(!format!("{error}").contains(TEST_KEY));
        assert!(!format!("{error:?}").contains(TEST_KEY));
    }
}

#[tokio::test]
async fn split_utf8_frames_keep_complete_text_and_reject_broken_streams() {
    let transport = Arc::new(RecordingTransport::new(vec![]));
    let adapter = provider_with(transport, TEST_KEY, Duration::from_secs(5));
    let frame = chunk(json!([{"text":"泰🌱"}]), Some("STOP"), None);
    crate::openai::stream_checks::check_utf8_frames(frame, |response| adapter.stream_sse(response))
        .await;
}

#[tokio::test]
async fn stream_disconnect_after_start_is_a_network_error() {
    let body = text_chunk("partial");
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
    let events = collect(
        provider
            .stream(chat_request(MODEL))
            .await
            .expect("stream starts"),
    )
    .await;
    assert!(matches!(
        events.last(),
        Some(Err(ProviderError::Network(_)))
    ));
}

#[tokio::test]
async fn sse_error_events_map_to_provider_errors() {
    for (code, status, message, expected) in [
        (429, "RESOURCE_EXHAUSTED", "slow down", "rate_limited"),
        (400, "INVALID_ARGUMENT", "API key not valid", "invalid_key"),
        (
            400,
            "INVALID_ARGUMENT",
            "The input token count exceeds the maximum number of tokens allowed",
            "context_overflow",
        ),
        (503, "UNAVAILABLE", "overloaded", "http"),
    ] {
        let body = sse(json!({
            "error": { "code": code, "status": status, "message": message }
        }));
        let transport = Arc::new(RecordingTransport::new(vec![Ok(
            ProviderResponse::mock_sse(body),
        )]));
        let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
        let events = collect(
            provider
                .stream(chat_request(MODEL))
                .await
                .expect("stream starts"),
        )
        .await;
        let error = events
            .iter()
            .find_map(|event| event.as_ref().err())
            .expect("the stream reports an error");
        match expected {
            "rate_limited" => assert!(matches!(error, ProviderError::RateLimited)),
            "invalid_key" => assert!(matches!(error, ProviderError::InvalidKey)),
            "context_overflow" => assert!(matches!(error, ProviderError::ContextOverflow)),
            "http" => assert!(matches!(error, ProviderError::Http(503, _))),
            _ => unreachable!("known expectation"),
        }
    }
}

#[test]
fn capabilities_resolve_builtin_google_and_user_override() {
    let provider = provider_with(
        Arc::new(RecordingTransport::new(Vec::new())),
        TEST_KEY,
        Duration::from_secs(5),
    );
    let built_in = provider.capabilities(MODEL);
    assert_eq!(built_in.source, CapabilitySource::Builtin);
    assert!(built_in.tools);
    assert!(built_in.context_window > 0);
    let unknown = provider.capabilities("unknown-gemini-model");
    assert_eq!(unknown.source, CapabilitySource::Default);

    let mut overridden = built_in.clone();
    overridden.context_window = 42;
    provider
        .set_user_override(MODEL, overridden)
        .expect("set override");
    assert_eq!(provider.capabilities(MODEL).context_window, 42);
    assert_eq!(
        provider.capabilities(MODEL).source,
        CapabilitySource::UserOverride
    );
    assert!(provider.clear_user_override(MODEL).expect("clear override"));
    assert_eq!(
        provider.capabilities(MODEL).source,
        CapabilitySource::Builtin
    );
}

#[tokio::test]
async fn catalog_follows_gemini_pages_without_including_non_chat_models() {
    let replies = [
        json!({"models":[{"name":"models/embed","supportedGenerationMethods":["embedContent"]}],
            "nextPageToken":"opaque+/="}),
        json!({"models":[{"name":"models/gemini-later","supportedGenerationMethods":["generateContent"],
            "inputTokenLimit":65432}]}),
    ];
    let transport = Arc::new(RecordingTransport::new(
        replies
            .into_iter()
            .map(|page| Ok(ProviderResponse::mock_json(200, page)))
            .collect(),
    ));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(30));
    let catalog = provider.model_catalog().await.unwrap();
    assert!(!catalog.is_partial());
    assert!(catalog.search("embed").is_empty());
    assert_eq!(catalog.search("later")[0].context_window, Some(65432));
    assert_eq!(catalog.search("")[0].id, "gemini-later");
    let requests = transport.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].path, "/v1beta/models");
    assert!(requests[1].query_has("pageSize=1000"));
    assert!(requests[1].query_has("pageToken=opaque%2B%2F%3D"));
    assert!(requests[1].timeout.unwrap() <= Duration::from_secs(10));
}

#[tokio::test]
async fn model_list_uses_the_ten_second_cap_and_context_windows() {
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_json(
            200,
            json!({
                "models": [
                    {
                        "name": "models/text-embedding-004",
                        "inputTokenLimit": 2048,
                        "supportedGenerationMethods": ["embedContent"]
                    },
                    {
                        "name": "models/gemini-3.1-pro-preview",
                        "inputTokenLimit": 1048576,
                        "outputTokenLimit": 65536,
                        "supportedGenerationMethods": ["generateContent", "countTokens"]
                    },
                    {
                        "name": "models/gemini-2.5-flash",
                        "supportedGenerationMethods": ["generateContent"]
                    }
                ]
            }),
        ),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(120));
    let models = provider.list_models().await.expect("models load");
    assert!(models.iter().all(|model| model.id != "text-embedding-004"));
    let pro = models
        .iter()
        .find(|model| model.id == "gemini-3.1-pro-preview")
        .expect("pro is listed");
    assert_eq!(pro.context_window, Some(1_048_576));
    let flash = models
        .iter()
        .find(|model| model.id == "gemini-2.5-flash")
        .expect("flash is listed");
    assert_eq!(
        flash.context_window,
        builtin(Vendor::Google, "gemini-2.5-flash").map(|cap| cap.context_window)
    );
    let request = transport.requests().remove(0);
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/v1beta/models");
    assert!(request.query_has("pageSize=1000"));
    assert_eq!(request.timeout, Some(Duration::from_secs(10)));
    assert_eq!(request.header("x-goog-api-key"), Some(TEST_KEY));
}

#[tokio::test]
async fn non_streaming_fallback_parses_text_tool_use_and_usage() {
    let response = json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [
                    { "text": "Hi" },
                    {
                        "functionCall": {
                            "id": "call_1",
                            "name": "echo",
                            "args": { "text": "hi" }
                        },
                        "thoughtSignature": "sig-json"
                    }
                ]
            },
            "finishReason": "STOP"
        }],
        "usageMetadata": {
            "promptTokenCount": 4,
            "cachedContentTokenCount": 0,
            "candidatesTokenCount": 3,
            "totalTokenCount": 7
        }
    });
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_json(200, response),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let mut capabilities = provider.capabilities(MODEL);
    capabilities.streaming = false;
    provider
        .set_user_override(MODEL, capabilities)
        .expect("set override");

    let events = collect(
        provider
            .stream(chat_request_with_echo(MODEL))
            .await
            .expect("stream starts"),
    )
    .await;
    assert!(events.contains(&Ok(StreamEvent::TextDelta("Hi".to_owned()))));
    let call = events
        .iter()
        .find_map(|event| match event {
            Ok(StreamEvent::ToolCall(call)) => Some(call),
            _ => None,
        })
        .expect("tool call");
    assert_eq!(
        call.provider_state.as_ref().expect("raw")["thoughtSignature"],
        "sig-json"
    );
    assert!(events.contains(&Ok(StreamEvent::Usage(Usage {
        input: Some(4),
        cached_input: Some(0),
        cache_write_input: None,
        output: Some(3),
        reasoning_output: None,
        total: Some(7),
    }))));
    assert!(matches!(
        events.last(),
        Some(Ok(StreamEvent::Done(StopReason::ToolUse)))
    ));
    let request = transport.requests().remove(0);
    assert!(request.path.ends_with(":generateContent"));
    assert!(!request.query_has("alt=sse"));
}

#[tokio::test]
async fn safety_blocks_and_truncated_calls_are_not_executed() {
    let safety = chunk(
        json!([{ "text": "blocked" }]),
        Some("SAFETY"),
        Some(json!({ "promptTokenCount": 1, "candidatesTokenCount": 1 })),
    );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(safety),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
    let events = collect(
        provider
            .stream(chat_request(MODEL))
            .await
            .expect("stream starts"),
    )
    .await;
    assert!(matches!(
        events.last(),
        Some(Ok(StreamEvent::Done(StopReason::ContentFilter)))
    ));

    let blocked = sse(json!({
        "promptFeedback": { "blockReason": "SAFETY" },
        "usageMetadata": { "promptTokenCount": 1 }
    }));
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(blocked),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
    let events = collect(
        provider
            .stream(chat_request(MODEL))
            .await
            .expect("stream starts"),
    )
    .await;
    assert!(matches!(
        events.last(),
        Some(Ok(StreamEvent::Done(StopReason::ContentFilter)))
    ));

    let truncated = chunk(
        json!([{
            "functionCall": {
                "name": "echo",
                "args": { "text": "partial" },
                "willContinue": true
            }
        }]),
        Some("MAX_TOKENS"),
        None,
    );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(truncated),
    )]));
    let provider = provider_with(transport, TEST_KEY, Duration::from_secs(5));
    let events = collect(
        provider
            .stream(chat_request_with_echo(MODEL))
            .await
            .expect("stream starts"),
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
async fn zero_argument_calls_are_complete_and_function_declarations_sort() {
    let body = chunk(
        json!([{ "functionCall": { "name": "echo" } }]),
        Some("STOP"),
        None,
    );
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let mut request = chat_request(MODEL);
    request.tools = vec![
        ToolSpec {
            name: "echo".to_owned(),
            description: "Echo.".to_owned(),
            schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
        ToolSpec {
            name: "alpha".to_owned(),
            description: "Alpha.".to_owned(),
            schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
    ];
    let events = collect(provider.stream(request).await.expect("stream starts")).await;
    let call = events
        .iter()
        .find_map(|event| match event {
            Ok(StreamEvent::ToolCall(call)) => Some(call),
            _ => None,
        })
        .expect("zero-argument call is complete");
    assert_eq!(call.args, json!({}));
    let body = transport.requests().remove(0).body_json();
    assert_eq!(body["tools"][0]["functionDeclarations"][0]["name"], "alpha");
    assert_eq!(body["tools"][0]["functionDeclarations"][1]["name"], "echo");
}

#[tokio::test]
async fn request_path_uses_the_validated_model_and_official_api_version() {
    let body = chunk(json!([{ "text": "ok" }]), Some("STOP"), None);
    let transport = Arc::new(RecordingTransport::new(vec![Ok(
        ProviderResponse::mock_sse(body),
    )]));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    collect(
        provider
            .stream(chat_request(MODEL))
            .await
            .expect("stream starts"),
    )
    .await;
    let request = transport.requests().remove(0);
    assert_eq!(
        request.path,
        format!("/{GEMINI_API_VERSION}/models/{MODEL}:streamGenerateContent")
    );
    assert!(request.query_has("alt=sse"));
    assert_eq!(request.header("x-goog-api-key"), Some(TEST_KEY));
}

#[tokio::test]
async fn self_check_uses_shared_orchestration_and_forces_probes() {
    let cache_calls = Arc::new(AtomicUsize::new(0));
    let transport = Arc::new(ScriptedTransport::new(move |request| {
        let body = request.body_json();
        let system = body["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap_or_default();
        let response: String = if system.starts_with(crate::selfcheck::TOOLS_PROBE_SYSTEM_PREFIX) {
            chunk(
                json!([tool_part(
                    "echo",
                    "call_self",
                    json!({ "text": crate::selfcheck::TOOLS_MARKER }),
                    Some("sig-self")
                )]),
                Some("STOP"),
                Some(json!({ "promptTokenCount": 1, "candidatesTokenCount": 1 })),
            )
        } else if system == crate::selfcheck::STREAMING_PROBE_SYSTEM {
            text_chunk("one") + &text_chunk("two") + &chunk(json!([]), Some("STOP"), None)
        } else if system == crate::selfcheck::LONG_CONTEXT_PROBE_SYSTEM {
            chunk(
                json!([{ "text": crate::selfcheck::LONG_CONTEXT_MARKER }]),
                Some("STOP"),
                None,
            )
        } else {
            let call = cache_calls.fetch_add(1, Ordering::SeqCst);
            chunk(
                json!([{ "text": "ok" }]),
                Some("STOP"),
                Some(json!({
                    "promptTokenCount": 256,
                    "cachedContentTokenCount": if call == 0 { 0 } else { 128 },
                    "candidatesTokenCount": 1
                })),
            )
        };
        Ok(ProviderResponse::mock_sse(response))
    }));
    let provider = provider_with(transport.clone(), TEST_KEY, Duration::from_secs(5));
    let mut overridden = provider.capabilities(MODEL);
    overridden.tools = false;
    overridden.streaming = false;
    provider
        .set_user_override(MODEL, overridden)
        .expect("set override");

    let report = provider.run_self_check(MODEL).await;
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
    assert!(report.items.iter().all(|item| item.passed), "{report:?}");
    assert!(provider.clear_user_override(MODEL).expect("clear override"));
    let capabilities = provider.capabilities(MODEL);
    assert_eq!(capabilities.source, CapabilitySource::SelfCheck);
    assert!(capabilities.tools);
    assert!(capabilities.streaming);
    assert!(capabilities.prompt_cache);

    let requests = transport.requests();
    assert_eq!(requests.len(), 5);
    assert!(requests[0].body_json()["tools"].is_array());
    assert!(requests[1].path.ends_with(":streamGenerateContent"));
    assert!(requests[1].query_has("alt=sse"));
    assert_eq!(
        requests[3].body_json()["systemInstruction"]["parts"][0]["text"],
        requests[4].body_json()["systemInstruction"]["parts"][0]["text"]
    );
}

struct RoundTripResponder;

impl Respond for RoundTripResponder {
    fn respond(&self, request: &WireRequest) -> ResponseTemplate {
        let body: Value =
            serde_json::from_slice(&request.body).expect("round-trip request body is JSON");
        let responses = body["contents"]
            .as_array()
            .map(|contents| {
                contents
                    .iter()
                    .filter_map(|content| content["parts"].as_array())
                    .flatten()
                    .filter(|part| part.get("functionResponse").is_some())
                    .count()
            })
            .unwrap_or(0);
        let body = match responses {
            0 => {
                text_chunk("checking")
                    + &chunk(
                        json!([
                            tool_part("echo", "call_1", json!({ "text": "first" }), None),
                            tool_part("echo", "call_2", json!({ "text": "second" }), None)
                        ]),
                        None,
                        None,
                    )
                    + &chunk(
                        json!([{ "text": "", "thoughtSignature": "sig-parallel" }]),
                        Some("STOP"),
                        Some(json!({ "promptTokenCount": 8, "candidatesTokenCount": 2 })),
                    )
            }
            2 => {
                chunk(
                    json!([tool_part(
                        "echo",
                        "call_3",
                        json!({ "text": "third" }),
                        None
                    )]),
                    None,
                    None,
                ) + &chunk(
                    json!([{ "text": "", "thoughtSignature": "sig-sequential" }]),
                    Some("STOP"),
                    Some(json!({ "promptTokenCount": 12, "candidatesTokenCount": 3 })),
                )
            }
            _ => chunk(
                json!([{ "text": "done" }]),
                Some("STOP"),
                Some(json!({ "promptTokenCount": 16, "candidatesTokenCount": 1 })),
            ),
        };
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(body)
    }
}

fn sse_response(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

#[tokio::test]
async fn wiremock_round_trip_covers_parallel_sequential_and_function_responses() {
    let server = WiremockMockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(RoundTripResponder)
        .mount(&server)
        .await;

    let provider = GeminiProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &StaticKeySource::new(TEST_KEY),
    )
    .expect("provider connects to the mock server");

    let first = collect(
        provider
            .stream(chat_request_with_echo(MODEL))
            .await
            .expect("first stream starts"),
    )
    .await;
    let calls = first
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::ToolCall(call)) => Some(call.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].provider_state.as_ref().expect("raw")["thoughtSignature"],
        "sig-parallel"
    );
    assert!(
        calls[1]
            .provider_state
            .as_ref()
            .expect("raw")
            .get("thoughtSignature")
            .is_none()
    );

    let mut second = chat_request_with_echo(MODEL);
    second.messages.push(Message {
        role: Role::Assistant,
        parts: calls
            .iter()
            .map(|call| Part::ToolCall(call.clone()))
            .collect(),
        interrupted: false,
    });
    second.messages.push(Message {
        role: Role::Tool,
        parts: vec![
            Part::ToolResult {
                tool_call_id: calls[0].id.clone(),
                content: "first-result".to_owned(),
                is_error: false,
            },
            Part::ToolResult {
                tool_call_id: calls[1].id.clone(),
                content: "second-result".to_owned(),
                is_error: false,
            },
        ],
        interrupted: false,
    });
    let second_events = collect(
        provider
            .stream(second.clone())
            .await
            .expect("second stream starts"),
    )
    .await;
    let third_call = second_events
        .iter()
        .find_map(|event| match event {
            Ok(StreamEvent::ToolCall(call)) => Some(call.clone()),
            _ => None,
        })
        .expect("sequential call");
    assert_eq!(
        third_call.provider_state.as_ref().expect("raw")["thoughtSignature"],
        "sig-sequential"
    );

    let mut third = second;
    third.messages.push(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(third_call.clone())],
        interrupted: false,
    });
    third.messages.push(Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: third_call.id.clone(),
            content: "third-result".to_owned(),
            is_error: false,
        }],
        interrupted: false,
    });
    let final_events = collect(provider.stream(third).await.expect("third stream starts")).await;
    assert!(final_events.contains(&Ok(StreamEvent::TextDelta("done".to_owned()))));
    assert!(matches!(
        final_events.last(),
        Some(Ok(StreamEvent::Done(StopReason::EndTurn)))
    ));

    let requests = server
        .received_requests()
        .await
        .expect("requests are recorded");
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert_eq!(
            request
                .headers
                .get("x-goog-api-key")
                .and_then(|value| value.to_str().ok()),
            Some(TEST_KEY)
        );
        assert!(request.headers.get("authorization").is_none());
        assert!(request.url.path().ends_with(":streamGenerateContent"));
        assert!(request.url.query().unwrap_or_default().contains("alt=sse"));
        assert!(!request.url.query().unwrap_or_default().contains("key="));
    }
    let second_body: Value =
        serde_json::from_slice(&requests[1].body).expect("second body is JSON");
    let model_parts = second_body["contents"][1]["parts"]
        .as_array()
        .expect("model parts");
    assert_eq!(model_parts[0]["functionCall"]["id"], "call_1");
    assert_eq!(model_parts[0]["thoughtSignature"], "sig-parallel");
    assert!(model_parts[1].get("thoughtSignature").is_none());
    let responses = second_body["contents"][2]["parts"]
        .as_array()
        .expect("function responses");
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0]["functionResponse"]["name"], "echo");
    assert_eq!(responses[0]["functionResponse"]["id"], "call_1");
    assert_eq!(
        responses[0]["functionResponse"]["response"],
        json!({ "output": "first-result" })
    );
    assert_eq!(responses[1]["functionResponse"]["id"], "call_2");
    assert_eq!(
        responses[1]["functionResponse"]["response"],
        json!({ "output": "second-result" })
    );

    let third_body: Value = serde_json::from_slice(&requests[2].body).expect("third body is JSON");
    assert_eq!(
        third_body["contents"][1]["parts"][0]["thoughtSignature"],
        "sig-parallel"
    );
    assert!(
        third_body["contents"][1]["parts"][1]
            .get("thoughtSignature")
            .is_none()
    );
    assert_eq!(
        third_body["contents"][3]["parts"][0]["thoughtSignature"],
        "sig-sequential"
    );
    assert_eq!(
        third_body["contents"][4]["parts"][0]["functionResponse"]["name"],
        "echo"
    );
    assert_eq!(
        third_body["contents"][4]["parts"][0]["functionResponse"]["response"],
        json!({ "output": "third-result" })
    );
}

#[tokio::test]
async fn wiremock_replays_missing_signature_with_the_sentinel() {
    let server = WiremockMockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(sse_response(chunk(
            json!([{ "text": "done" }]),
            Some("STOP"),
            None,
        )))
        .mount(&server)
        .await;
    let provider = GeminiProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &StaticKeySource::new(TEST_KEY),
    )
    .expect("provider connects");
    let call = ToolCall {
        id: "old_call".to_owned(),
        name: "echo".to_owned(),
        args: json!({ "text": "old" }),
        provider_state: None,
    };
    let mut request = chat_request_with_echo(MODEL);
    request.messages.push(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(call.clone())],
        interrupted: false,
    });
    request.messages.push(Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            tool_call_id: call.id,
            content: "old-result".to_owned(),
            is_error: false,
        }],
        interrupted: false,
    });
    collect(provider.stream(request).await.expect("stream starts")).await;
    let requests = server.received_requests().await.expect("requests recorded");
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).expect("body is JSON");
    assert_eq!(
        body["contents"][1]["parts"][0]["thoughtSignature"],
        MISSING_SIGNATURE
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["name"],
        "echo"
    );
    assert!(!requests[0].url.query().unwrap_or_default().contains("key="));
}

#[tokio::test]
async fn wiremock_model_list_uses_the_official_endpoint() {
    let server = WiremockMockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [{
                "name": "models/gemini-3.1-pro-preview",
                "inputTokenLimit": 1048576,
                "supportedGenerationMethods": ["generateContent"]
            }]
        })))
        .mount(&server)
        .await;
    let provider = GeminiProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &StaticKeySource::new(TEST_KEY),
    )
    .expect("provider connects");
    let models = provider.list_models().await.expect("models load");
    assert_eq!(models[0].id, "gemini-3.1-pro-preview");
    assert_eq!(models[0].context_window, Some(1_048_576));
    let requests = server.received_requests().await.expect("requests recorded");
    assert_eq!(requests[0].url.path(), "/v1beta/models");
    assert!(
        requests[0]
            .url
            .query()
            .unwrap_or_default()
            .contains("pageSize=1000")
    );
    assert_eq!(
        requests[0]
            .headers
            .get("x-goog-api-key")
            .and_then(|value| value.to_str().ok()),
        Some(TEST_KEY)
    );
}

#[tokio::test]
async fn retry_after_header_wraps_a_retryable_rate_limit() {
    let server = WiremockMockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "2")
                .set_body_json(json!({
                    "error": {
                        "code": 429,
                        "status": "RESOURCE_EXHAUSTED",
                        "message": "slow down"
                    }
                })),
        )
        .mount(&server)
        .await;
    let provider = GeminiProvider::connect_with_source(
        config(server.uri(), Duration::from_secs(5)),
        &StaticKeySource::new(TEST_KEY),
    )
    .expect("provider connects");
    let error = provider
        .stream(chat_request(MODEL))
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

fn first_tool_call(queue: &mut VecDeque<Result<StreamEvent, ProviderError>>) -> ToolCall {
    queue
        .pop_front()
        .and_then(|event| match event {
            Ok(StreamEvent::ToolCall(call)) => Some(call),
            _ => None,
        })
        .expect("the first event must be a tool call")
}

#[test]
fn signed_raw_part_survives_receipt_and_replay_with_original_spelling() {
    let raw = json!({"functionCall": {"name": "echo", "args": {"text": "hello"}},
        "thought_signature": "original", "extra": [true, 17]});
    let mut accumulator = super::Accumulator::default();
    let mut queue = VecDeque::new();
    accumulator
        .push_parts(std::slice::from_ref(&raw), &mut queue)
        .unwrap();
    accumulator
        .finish_into(StopReason::EndTurn, &mut queue)
        .unwrap();
    let call = first_tool_call(&mut queue);
    assert_eq!(call.provider_state.as_ref(), Some(&raw));
    let message = Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(call)],
        interrupted: false,
    };
    assert_eq!(super::assistant_parts(&message).unwrap(), vec![raw]);
}

#[test]
fn placeholders_cannot_hide_real_signatures() {
    let first = tool_part("echo", "one", json!({}), Some(MISSING_SIGNATURE));
    let mut sibling = tool_part("echo", "two", json!({}), Some(""));
    sibling["thought_signature"] = json!("real-sibling");
    let mut history = vec![first.clone(), sibling];
    super::normalize_signatures(&mut history, &[0, 1]);
    assert_eq!(history[0]["thoughtSignature"], "real-sibling");
    assert!(history[1].get("thought_signature").is_none());
    let mut accumulator = super::Accumulator::default();
    let mut queue = VecDeque::new();
    accumulator
        .push_parts(
            &[
                first,
                json!({"text": "", "thought_signature":"real-trailing"}),
            ],
            &mut queue,
        )
        .unwrap();
    accumulator
        .finish_into(StopReason::EndTurn, &mut queue)
        .unwrap();
    assert!(
        matches!(queue.pop_front(), Some(Ok(StreamEvent::ToolCall(call))) if call.provider_state.as_ref().unwrap()["thoughtSignature"] == "real-trailing")
    );
}

#[tokio::test]
async fn done_marker_without_official_finish_does_not_release_calls() {
    let body = chunk(
        json!([tool_part("echo", "one", json!({}), None)]),
        None,
        None,
    ) + "data: [DONE]\n\n";
    let provider = provider_with(
        Arc::new(RecordingTransport::new(vec![Ok(
            ProviderResponse::mock_sse(body),
        )])),
        TEST_KEY,
        Duration::from_secs(5),
    );
    let events = collect(
        provider
            .stream(chat_request_with_echo(MODEL))
            .await
            .unwrap(),
    )
    .await;
    assert!(matches!(
        events.as_slice(),
        [Err(ProviderError::Network(_))]
    ));
}

#[test]
fn continuation_with_matching_id_reuses_name_and_combines_arguments() {
    let mut a = super::Accumulator::default();
    let mut queue = VecDeque::new();
    a.push_parts(
        &[tool_part("echo", "one", json!({"left":1}), None)],
        &mut queue,
    )
    .unwrap();
    a.push_parts(
        &[json!({"functionCall":{"id":"one", "args":{"right":2}}})],
        &mut queue,
    )
    .unwrap();
    a.finish_into(StopReason::EndTurn, &mut queue).unwrap();
    let call = first_tool_call(&mut queue);
    assert_eq!(call.args, json!({"left":1,"right":2}));
    assert_eq!(
        call.provider_state.unwrap()["functionCall"]["args"],
        call.args
    );
}

#[test]
fn truncation_before_arguments_does_not_release_a_zero_argument_call() {
    let mut a = super::Accumulator::default();
    let mut queue = VecDeque::new();
    a.push_parts(&[json!({"functionCall":{"name":"echo"}})], &mut queue)
        .unwrap();
    a.finish_into(StopReason::MaxTokens, &mut queue).unwrap();
    assert_eq!(
        queue.into_iter().collect::<Vec<_>>(),
        vec![Ok(StreamEvent::Done(StopReason::MaxTokens))]
    );
}

#[tokio::test]
async fn interrupted_error_body_preserves_known_http_status() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        for line in BufReader::new(&socket).lines() {
            if line.unwrap().is_empty() {
                break;
            }
        }
        socket.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 1000\r\nConnection: close\r\n\r\nshort").unwrap();
    });
    let provider = GeminiProvider::connect_with_source(
        config(format!("http://{address}"), Duration::from_secs(2)),
        &StaticKeySource::new(TEST_KEY),
    )
    .unwrap();
    let error = provider.list_models().await.unwrap_err();
    server.join().unwrap();
    assert_eq!(error, ProviderError::InvalidKey);
}
