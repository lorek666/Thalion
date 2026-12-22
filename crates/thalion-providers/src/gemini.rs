//! Gemini `generateContent` provider.
//!
//! Gemini 3+ requires function-call thought signatures to be replayed with the
//! original part; this module keeps that raw part in `ToolCall.provider_state`.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use eventsource_stream::{EventStreamError, Eventsource};
use futures::stream::{self, BoxStream, StreamExt};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use reqwest::{Client, Method, Request, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thalion_core::provider::{
    CacheInputAccounting, ChatRequest, ModelCapabilities, ModelInfo, Provider, ProviderError,
    SelfCheckReport, StopReason, StreamEvent, ToolCall, Usage,
};
use thalion_core::session::{Message, Part, Role};
use thalion_core::store::{StoreError, thalion_home};
use time::OffsetDateTime;

use crate::catalog::{Continuation, MAX_PAGES, ModelCatalog, Page, collect_pages, read_page};
use crate::openai::{
    ErrorResponse, KeySource, KeyringSource, ProviderInitError, ProviderResponse, SecretKey,
    classify_reqwest_error, map_http_error, normalize_base_url, normalized_timeout, retry_after,
    retryable,
};
use crate::registry::{CapabilityStore, Vendor, builtin, conservative_default};
use crate::selfcheck::{
    CACHE_PROBE_KEY, LONG_CONTEXT_PROBE_SYSTEM, STREAMING_PROBE_SYSTEM, TOOLS_PROBE_SYSTEM_PREFIX,
};

/// The official Gemini API root. No relay or third-party address is built in.
pub const OFFICIAL_BASE_URL: &str = "https://generativelanguage.googleapis.com";
/// The API version used by every request.
pub const GEMINI_API_VERSION: &str = "v1beta";
/// The sentinel used only when no real thought signature can be recovered.
pub(crate) const MISSING_SIGNATURE: &str = "skip_thought_signature_validator";

const PROVIDER_ID: &str = "gemini";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;

#[async_trait]
trait GeminiTransport: Send + Sync {
    async fn send(&self, request: Request) -> Result<ProviderResponse, ProviderError>;
}

#[async_trait]
impl GeminiTransport for Client {
    async fn send(&self, request: Request) -> Result<ProviderResponse, ProviderError> {
        self.execute(request)
            .await
            .map(ProviderResponse::Http)
            .map_err(classify_reqwest_error)
    }
}

/// How to reach the official Gemini API.
///
/// The public constructor uses the official endpoint. Desktop choices supply
/// a bundled preset; tests can use a local fixture.
#[derive(Debug, Clone)]
pub struct GeminiConfig {
    base_url: String,
    pub keyring_service: String,
    pub keyring_account: String,
    pub timeout: Duration,
}

impl GeminiConfig {
    /// Use the official Gemini API.
    pub fn official(
        keyring_service: impl Into<String>,
        keyring_account: impl Into<String>,
    ) -> Self {
        Self::with_base_url(OFFICIAL_BASE_URL, keyring_service, keyring_account)
    }

    pub(crate) fn with_base_url(
        base_url: impl Into<String>,
        keyring_service: impl Into<String>,
        keyring_account: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            keyring_service: keyring_service.into(),
            keyring_account: keyring_account.into(),
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

/// An official Gemini `generateContent` endpoint.
pub struct GeminiProvider {
    transport: Arc<dyn GeminiTransport>,
    base_url: Url,
    api_key: SecretKey,
    timeout: Duration,
    capabilities: CapabilityStore,
}

impl fmt::Debug for GeminiProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GeminiProvider")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl GeminiProvider {
    /// Read the key from the OS keyring and create the provider.
    pub fn connect(config: GeminiConfig) -> Result<Self, ProviderInitError> {
        Self::connect_in(config, &KeyringSource, &thalion_home())
    }

    pub(crate) fn connect_in(
        config: GeminiConfig,
        source: &dyn KeySource,
        home: &std::path::Path,
    ) -> Result<Self, ProviderInitError> {
        let mut provider = Self::connect_with_source(config, source)?;
        let endpoint = provider.endpoint("models");
        provider.capabilities =
            CapabilityStore::persisted(home, endpoint.as_str(), OffsetDateTime::now_utc)
                .map_err(|_| ProviderInitError::CapabilityStorage)?;
        Ok(provider)
    }

    pub(crate) fn connect_with_source(
        config: GeminiConfig,
        source: &dyn KeySource,
    ) -> Result<Self, ProviderInitError> {
        let timeout = normalized_timeout(config.timeout);
        let client = Client::builder()
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .build()
            .map_err(ProviderInitError::Client)?;
        Self::assemble(
            config.base_url,
            &config.keyring_service,
            &config.keyring_account,
            timeout,
            source,
            Arc::new(client),
        )
    }

    #[cfg(test)]
    fn connect_with_source_and_transport(
        config: GeminiConfig,
        source: &dyn KeySource,
        transport: Arc<dyn GeminiTransport>,
    ) -> Result<Self, ProviderInitError> {
        Self::assemble(
            config.base_url,
            &config.keyring_service,
            &config.keyring_account,
            normalized_timeout(config.timeout),
            source,
            transport,
        )
    }

    fn assemble(
        base_url: String,
        keyring_service: &str,
        keyring_account: &str,
        timeout: Duration,
        source: &dyn KeySource,
        transport: Arc<dyn GeminiTransport>,
    ) -> Result<Self, ProviderInitError> {
        let base_url = normalize_base_url(&base_url).ok_or(ProviderInitError::BadUrl)?;
        let api_key = source.load(keyring_service, keyring_account)?;
        if api_key.is_empty() {
            return Err(ProviderInitError::EmptyKey);
        }
        Ok(Self {
            transport,
            base_url,
            api_key,
            timeout,
            capabilities: CapabilityStore::new(),
        })
    }

    /// The connection test: fetch the model list with the models timeout.
    pub async fn test_connection(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.list_models().await
    }

    /// Discover generation-capable models across bounded pages of the native Gemini endpoint.
    pub async fn model_catalog(&self) -> Result<ModelCatalog, ProviderError> {
        collect_pages(self.timeout, MAX_PAGES, |cursor, timeout| {
            self.model_page(cursor, timeout)
        })
        .await
    }

    #[cfg(any(test, feature = "manual-smoke"))]
    pub(crate) async fn manual_smoke(
        &self,
        model: &str,
    ) -> Result<crate::manual_smoke::Receipt, crate::manual_smoke::Failure> {
        crate::manual_smoke::verify(self, model, &self.capabilities).await
    }

    /// Manually rerun all four compatibility checks even when cached.
    pub async fn run_self_check(&self, model: &str) -> SelfCheckReport {
        self.checked(model, true).await.0
    }

    async fn checked(
        &self,
        model: &str,
        force: bool,
    ) -> (SelfCheckReport, Result<bool, StoreError>) {
        let baseline = builtin(Vendor::Google, model).unwrap_or_else(conservative_default);
        self.capabilities.check(self, model, baseline, force).await
    }

    /// Check compatibility using fresh cached results unless a retest was requested.
    /// Return whether the result is saved, or its typed local storage failure.
    pub async fn check_connection_model(
        &self,
        model: &str,
        retest: bool,
    ) -> Result<(SelfCheckReport, bool), StoreError> {
        let (report, saved) = self.checked(model, retest).await;
        Ok((report, saved?))
    }

    /// A user override wins over self-check and built-in capabilities.
    pub fn set_user_override(
        &self,
        model: impl Into<String>,
        capabilities: ModelCapabilities,
    ) -> Result<(), StoreError> {
        self.capabilities.set_override(&model.into(), capabilities)
    }

    /// Forget the user override of `model`.
    pub fn clear_user_override(&self, model: &str) -> Result<bool, StoreError> {
        self.capabilities.clear_override(model)
    }

    fn endpoint(&self, suffix: &str) -> Url {
        api_endpoint(&self.base_url, suffix)
    }

    fn http_request(
        &self,
        method: Method,
        url: Url,
        accept: &'static str,
    ) -> Result<Request, ProviderError> {
        let mut request = Request::new(method, url);
        let mut key =
            HeaderValue::from_str(self.api_key.expose()).map_err(|_| ProviderError::InvalidKey)?;
        key.set_sensitive(true);
        request.headers_mut().insert("x-goog-api-key", key);
        request
            .headers_mut()
            .insert(ACCEPT, HeaderValue::from_static(accept));
        Ok(request)
    }

    async fn model_page(
        &self,
        cursor: Option<String>,
        timeout: Duration,
    ) -> Result<Page, ProviderError> {
        let mut url = self.endpoint("models");
        url.query_pairs_mut().append_pair("pageSize", "1000");
        if let Some(cursor) = cursor {
            url.query_pairs_mut().append_pair("pageToken", &cursor);
        }
        let mut request = self.http_request(Method::GET, url, "application/json")?;
        *request.timeout_mut() = Some(timeout);
        let response = self.transport.send(request).await?;
        if !response.is_success() {
            let status = response.status();
            let body = self.read_error_body(response).await;
            return Err(map_gemini_http_error(status, &body));
        }
        let list: WireModelList = read_page(response).await?;
        let parsed = list
            .models
            .into_iter()
            .filter(|model| {
                model
                    .supported_generation_methods
                    .iter()
                    .any(|method| method == "generateContent")
            })
            .filter_map(|model| {
                let id = model
                    .name
                    .strip_prefix("models/")
                    .unwrap_or(&model.name)
                    .to_owned();
                let context_window = model
                    .input_token_limit
                    .filter(|limit| *limit > 0)
                    .or_else(|| builtin(Vendor::Google, &id).map(|cap| cap.context_window));
                validate_model_id(&id).ok()?;
                Some(ModelInfo { id, context_window })
            })
            .collect();
        Page {
            models: parsed,
            next: list
                .next_page_token
                .filter(|token| !token.is_empty())
                .map_or(Continuation::End, Continuation::Cursor),
        }
        .checked(&self.api_key)
    }

    async fn read_error_body(&self, response: ProviderResponse) -> ErrorResponse {
        let mut body = Vec::new();
        let mut chunks = response.byte_stream();
        while let Some(chunk) = chunks.next().await {
            let Ok(chunk) = chunk else {
                return ErrorResponse::parse(&body, self.api_key.expose(), true);
            };
            let remaining = MAX_ERROR_BODY_BYTES.saturating_sub(body.len());
            if chunk.len() > remaining {
                body.extend_from_slice(&chunk[..remaining]);
                return ErrorResponse::parse(&body, self.api_key.expose(), true);
            }
            body.extend_from_slice(&chunk);
        }
        ErrorResponse::parse(&body, self.api_key.expose(), false)
    }

    pub(crate) async fn open_stream(
        &self,
        request: ChatRequest,
        streaming: Option<bool>,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        if request.model.contains(self.api_key.expose()) {
            return Err(ProviderError::Unsupported(
                "invalid model identifier".into(),
            ));
        }
        validate_model_id(&request.model)?;
        let capabilities = self.capabilities.resolve(Vendor::Google, &request.model);
        let mut mode = RequestMode::for_request(&request, &capabilities);
        mode.streaming = streaming.unwrap_or(mode.streaming);
        let wire = build_request(&request, mode)?;
        let body = serde_json::to_vec(&wire).map_err(|_| {
            ProviderError::Unsupported("the request was not serializable".to_owned())
        })?;
        let suffix = if mode.streaming {
            format!("models/{}:streamGenerateContent", request.model)
        } else {
            format!("models/{}:generateContent", request.model)
        };
        let mut url = self.endpoint(&suffix);
        if mode.streaming {
            url.query_pairs_mut().append_pair("alt", "sse");
        }
        let accept = if mode.streaming {
            "text/event-stream"
        } else {
            "application/json"
        };
        let mut http_request = self.http_request(Method::POST, url, accept)?;
        http_request
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        *http_request.body_mut() = Some(body.into());
        let response = self.transport.send(http_request).await?;
        if !response.is_success() {
            let received = OffsetDateTime::now_utc();
            let status = response.status();
            let delay = response
                .retry_after()
                .and_then(|value| retry_after(value, received));
            let body = self.read_error_body(response).await;
            let error = map_gemini_http_error(status, &body);
            return Err(match &error {
                ProviderError::Timeout if status == 408 => retryable(error, delay),
                ProviderError::RateLimited | ProviderError::Http(500..=599, _)
                    if delay.is_some() =>
                {
                    retryable(error, delay)
                }
                _ => error,
            });
        }

        let is_json = response
            .content_type()
            .map(|value| value.to_ascii_lowercase().contains("application/json"))
            .unwrap_or(false);
        if is_json {
            self.non_stream_stream(response).await
        } else {
            Ok(self.stream_sse(response))
        }
    }

    async fn non_stream_stream(
        &self,
        response: ProviderResponse,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let body = response.text().await?;
        let value: Value = serde_json::from_str(&body).map_err(|_| {
            ProviderError::Network("the completion response was not valid JSON".to_owned())
        })?;
        if let Some(error) = value.get("error") {
            return Err(map_gemini_json_error(error, self.api_key.expose()));
        }
        let chunk: WireChunk = serde_json::from_value(value).map_err(|_| {
            ProviderError::Network("the completion response had an unexpected shape".to_owned())
        })?;
        let mut queue = VecDeque::new();
        if let Some(usage) = chunk.usage_metadata {
            queue.push_back(Ok(StreamEvent::Usage(usage.into_usage())));
        }
        let blocked = chunk
            .prompt_feedback
            .as_ref()
            .and_then(|feedback| feedback.block_reason.as_ref())
            .is_some();
        let candidate = chunk.candidates.into_iter().next();
        let mut accumulator = Accumulator::default();
        let mut finish = None;
        if let Some(candidate) = candidate {
            if let Some(content) = candidate.content {
                accumulator.push_parts(&content.parts, &mut queue)?;
            }
            finish = candidate.finish_reason;
        }
        if blocked {
            accumulator.finish_into(StopReason::ContentFilter, &mut queue)?;
        } else {
            let finish = finish.ok_or_else(|| {
                ProviderError::Network("the completion response had no finish reason".to_owned())
            })?;
            accumulator.finish_into(map_finish_reason(&finish), &mut queue)?;
        }
        Ok(Box::pin(stream::iter(queue)))
    }

    fn stream_sse(
        &self,
        response: ProviderResponse,
    ) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let sse: BoxStream<
            'static,
            Result<eventsource_stream::Event, EventStreamError<ProviderError>>,
        > = Box::pin(response.byte_stream().eventsource());
        let state = StreamState {
            sse,
            api_key: self.api_key.expose().to_owned(),
            usage: None,
            finish: None,
            blocked: false,
            accumulator: Accumulator::default(),
            ended: false,
            queue: VecDeque::new(),
        };
        Box::pin(stream::unfold(state, |mut state| async move {
            loop {
                if let Some(item) = state.queue.pop_front() {
                    return Some((item, state));
                }
                if state.ended {
                    return None;
                }
                match state.sse.next().await {
                    Some(Ok(event)) => {
                        if let Err(error) = state.handle_data(&event.data) {
                            state.queue.push_back(Err(error));
                            state.ended = true;
                        }
                    }
                    Some(Err(error)) => {
                        state.queue.push_back(Err(classify_sse_error(error)));
                        state.ended = true;
                    }
                    None => {
                        if state.blocked || state.finish.is_some() {
                            if let Err(error) = state.finish_stream() {
                                state.queue.push_back(Err(error));
                            }
                        } else {
                            state.queue.push_back(Err(ProviderError::Network(
                                "the response stream ended before a finish reason".to_owned(),
                            )));
                        }
                        state.ended = true;
                    }
                }
            }
        }))
    }
}

#[async_trait]
impl Provider for GeminiProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn capabilities(&self, model: &str) -> ModelCapabilities {
        self.capabilities.resolve(Vendor::Google, model)
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(collect_pages(self.timeout, 1, |cursor, timeout| {
            self.model_page(cursor, timeout)
        })
        .await?
        .search(""))
    }

    fn cache_input_accounting(&self) -> CacheInputAccounting {
        CacheInputAccounting::Inclusive
    }

    async fn self_check(&self, model: &str) -> SelfCheckReport {
        self.checked(model, false).await.0
    }

    async fn stream(
        &self,
        request: ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        self.open_stream(request, None).await
    }
}

#[derive(Clone, Copy)]
struct RequestMode {
    streaming: bool,
    tools: bool,
}

impl RequestMode {
    fn for_request(request: &ChatRequest, capabilities: &ModelCapabilities) -> Self {
        if request.system.starts_with(TOOLS_PROBE_SYSTEM_PREFIX) {
            Self {
                streaming: capabilities.streaming,
                tools: true,
            }
        } else if request.system == STREAMING_PROBE_SYSTEM {
            Self {
                streaming: true,
                tools: false,
            }
        } else if request.system == LONG_CONTEXT_PROBE_SYSTEM
            || request.cache_key.as_deref() == Some(CACHE_PROBE_KEY)
        {
            Self {
                streaming: capabilities.streaming,
                tools: false,
            }
        } else {
            Self {
                streaming: capabilities.streaming,
                tools: capabilities.tools,
            }
        }
    }
}

fn build_request(request: &ChatRequest, mode: RequestMode) -> Result<WireRequest, ProviderError> {
    let mut contents = wire_contents(&request.messages)?;
    if !request.dynamic_environment.is_empty() {
        let part = json!({"text": request.dynamic_environment});
        if let Some(last) = contents
            .last_mut()
            .filter(|last| last.role.as_deref() == Some("user"))
        {
            last.parts.push(part);
        } else {
            contents.push(WireContent {
                role: Some("user".into()),
                parts: vec![part],
            });
        }
    }
    let system_instruction = if request.system.is_empty() {
        None
    } else {
        Some(WireContent {
            role: None,
            parts: vec![json!({ "text": request.system })],
        })
    };
    let tools = if request.tools.is_empty() || !mode.tools {
        None
    } else {
        let mut tools = request.tools.clone();
        tools.sort_by(|left, right| left.name.cmp(&right.name));
        let declarations = tools
            .into_iter()
            .map(|tool| {
                Ok(WireFunctionDeclaration {
                    name: tool.name,
                    description: tool.description,
                    parameters: gemini_schema(&tool.schema)?,
                })
            })
            .collect::<Result<Vec<_>, ProviderError>>()?;
        Some(vec![WireTool {
            function_declarations: declarations,
        }])
    };
    Ok(WireRequest {
        system_instruction,
        contents,
        tools,
        generation_config: Some(WireGenerationConfig {
            max_output_tokens: request.max_output,
        }),
    })
}

#[cfg(debug_assertions)]
pub(crate) fn offline_eval_wire_body(
    request: ChatRequest,
    capabilities: ModelCapabilities,
) -> Result<Value, &'static str> {
    let mode = RequestMode::for_request(&request, &capabilities);
    let wire = build_request(&request, mode).map_err(|_| "wire construction failed")?;
    serde_json::to_value(wire).map_err(|_| "wire serialization failed")
}

fn wire_contents(messages: &[Message]) -> Result<Vec<WireContent>, ProviderError> {
    let mut out = Vec::new();
    let mut calls: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut index = 0;
    while index < messages.len() {
        match messages[index].role {
            Role::User => {
                let parts = user_parts(&messages[index], &calls)?;
                if !parts.is_empty() {
                    out.push(WireContent {
                        role: Some("user".to_owned()),
                        parts,
                    });
                }
                index += 1;
            }
            Role::Assistant => {
                record_calls(&messages[index], &mut calls);
                let parts = assistant_parts(&messages[index])?;
                if !parts.is_empty() {
                    out.push(WireContent {
                        role: Some("model".to_owned()),
                        parts,
                    });
                }
                index += 1;
            }
            Role::Tool => {
                let mut parts = Vec::new();
                while index < messages.len() && messages[index].role == Role::Tool {
                    for part in &messages[index].parts {
                        if let Part::ToolResult {
                            tool_call_id,
                            content,
                            is_error,
                        } = part
                        {
                            parts.push(function_response_part(
                                tool_call_id,
                                content,
                                *is_error,
                                &calls,
                            )?);
                        }
                    }
                    index += 1;
                }
                if !parts.is_empty() {
                    out.push(WireContent {
                        role: Some("user".to_owned()),
                        parts,
                    });
                }
            }
        }
    }
    Ok(out)
}

fn user_parts(
    message: &Message,
    calls: &HashMap<String, (String, Option<String>)>,
) -> Result<Vec<Value>, ProviderError> {
    let mut parts = Vec::new();
    for part in &message.parts {
        match part {
            Part::Text(text) if !text.is_empty() => parts.push(json!({ "text": text })),
            Part::ToolResult {
                tool_call_id,
                content,
                is_error,
            } => parts.push(function_response_part(
                tool_call_id,
                content,
                *is_error,
                calls,
            )?),
            _ => {}
        }
    }
    Ok(parts)
}

fn record_calls(message: &Message, calls: &mut HashMap<String, (String, Option<String>)>) {
    for part in &message.parts {
        if let Part::ToolCall(call) = part {
            let raw = call.provider_state.as_ref();
            let raw_name = raw
                .and_then(|value| value.get("functionCall"))
                .and_then(|call| call.get("name"))
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(&call.name)
                .to_owned();
            let raw_id = raw
                .and_then(|value| value.get("functionCall"))
                .and_then(|call| call.get("id"))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            calls.insert(call.id.clone(), (raw_name, raw_id));
        }
    }
}

fn function_response_part(
    tool_call_id: &str,
    content: &str,
    is_error: bool,
    calls: &HashMap<String, (String, Option<String>)>,
) -> Result<Value, ProviderError> {
    let (name, id) = calls.get(tool_call_id).ok_or_else(|| {
        ProviderError::Unsupported(format!(
            "the tool result for `{tool_call_id}` has no matching function call"
        ))
    })?;
    if name.is_empty() {
        return Err(ProviderError::Unsupported(
            "a function response had no function name".to_owned(),
        ));
    }
    let response = if is_error {
        json!({ "error": content })
    } else {
        json!({ "output": content })
    };
    let mut function_response = Map::new();
    function_response.insert("name".to_owned(), Value::String(name.clone()));
    function_response.insert("response".to_owned(), response);
    if let Some(id) = id {
        function_response.insert("id".to_owned(), Value::String(id.clone()));
    }
    Ok(json!({ "functionResponse": function_response }))
}

fn assistant_parts(message: &Message) -> Result<Vec<Value>, ProviderError> {
    let mut parts = Vec::new();
    let mut tool_parts = Vec::new();
    for part in &message.parts {
        match part {
            Part::Text(text) if !text.is_empty() => parts.push(json!({ "text": text })),
            Part::ToolCall(call) => {
                tool_parts.push(parts.len());
                parts.push(replay_part(call));
            }
            _ => {}
        }
    }
    normalize_signatures(&mut parts, &tool_parts);
    Ok(parts)
}

fn replay_part(call: &ToolCall) -> Value {
    if let Some(Value::Object(object)) = &call.provider_state
        && object.get("functionCall").is_some_and(Value::is_object)
    {
        return Value::Object(object.clone());
    }
    let mut function_call = Map::new();
    function_call.insert("name".to_owned(), Value::String(call.name.clone()));
    function_call.insert("args".to_owned(), call.args.clone());
    json!({ "functionCall": function_call })
}

fn normalize_signatures(parts: &mut [Value], indices: &[usize]) {
    let signature = indices
        .iter()
        .find_map(|&index| part_signature(&parts[index]))
        .unwrap_or(MISSING_SIGNATURE)
        .to_owned();
    for (position, &index) in indices.iter().enumerate() {
        set_part_signature(
            &mut parts[index],
            (position == 0).then_some(signature.as_str()),
        );
    }
}

const SIGNATURE_KEYS: [&str; 2] = ["thoughtSignature", "thought_signature"];

fn part_signature(part: &Value) -> Option<&str> {
    SIGNATURE_KEYS
        .iter()
        .filter_map(|key| part.get(*key)?.as_str())
        .find(|signature| !signature.is_empty() && *signature != MISSING_SIGNATURE)
}

fn set_part_signature(part: &mut Value, signature: Option<&str>) {
    let Some(object) = part.as_object_mut() else {
        return;
    };
    // Preserve the spelling of a valid raw signature, including on replay.
    let keep = signature.and_then(|wanted| {
        SIGNATURE_KEYS
            .into_iter()
            .find(|key| object.get(*key).and_then(Value::as_str) == Some(wanted))
    });
    for key in SIGNATURE_KEYS {
        if Some(key) != keep {
            object.remove(key);
        }
    }
    if keep.is_none()
        && let Some(signature) = signature
    {
        object.insert(
            "thoughtSignature".to_owned(),
            Value::String(signature.to_owned()),
        );
    }
}

fn classify_sse_error(error: EventStreamError<ProviderError>) -> ProviderError {
    match error {
        EventStreamError::Transport(_) => {
            ProviderError::Network("the response stream ended unexpectedly".to_owned())
        }
        EventStreamError::Utf8(_) => {
            ProviderError::Network("the response stream was not valid UTF-8".to_owned())
        }
        EventStreamError::Parser(_) => {
            ProviderError::Network("the response stream was not valid SSE".to_owned())
        }
    }
}

fn map_gemini_http_error(status: u16, body: &ErrorResponse) -> ProviderError {
    let lower = body.classification.to_ascii_lowercase();
    if status == 400
        && ["api key", "api_key", "unauthenticated", "permission"]
            .iter()
            .any(|needle| lower.contains(needle))
    {
        return ProviderError::InvalidKey;
    }
    map_http_error(status, body)
}

fn map_gemini_json_error(error: &Value, api_key: &str) -> ProviderError {
    let status = error
        .get("code")
        .and_then(Value::as_u64)
        .and_then(|code| u16::try_from(code).ok())
        .unwrap_or_else(|| match error.get("status").and_then(Value::as_str) {
            Some("UNAUTHENTICATED") => 401,
            Some("PERMISSION_DENIED") => 403,
            Some("NOT_FOUND") => 404,
            Some("DEADLINE_EXCEEDED") => 408,
            Some("RESOURCE_EXHAUSTED") => 429,
            Some("UNAVAILABLE") => 503,
            _ => 500,
        });
    let wrapped = json!({ "error": error });
    let body = ErrorResponse::parse(wrapped.to_string().as_bytes(), api_key, false);
    map_gemini_http_error(status, &body)
}

/// Map a Gemini `finishReason` to the core stop reason.
pub(crate) fn map_finish_reason(reason: &str) -> StopReason {
    match reason {
        "STOP" => StopReason::EndTurn,
        "MAX_TOKENS" => StopReason::MaxTokens,
        "SAFETY"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "RECITATION"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_RECITATION"
        | "ESCALATION"
        | "PUP_LIMITED_DISABLED" => StopReason::ContentFilter,
        other => StopReason::Other(other.to_owned()),
    }
}

/// Convert the tool-schema subset accepted by the project to Gemini's schema.
pub(crate) fn gemini_schema(schema: &Value) -> Result<Value, ProviderError> {
    convert_schema(schema)
}

fn convert_schema(schema: &Value) -> Result<Value, ProviderError> {
    let object = schema.as_object().ok_or_else(|| {
        ProviderError::Unsupported("a function schema must be an object".to_owned())
    })?;
    let mut out = Map::new();
    for (key, value) in object {
        match key.as_str() {
            "type" => {
                let kind = value.as_str().ok_or_else(|| {
                    ProviderError::Unsupported("a schema type must be a string".to_owned())
                })?;
                let kind = kind.to_ascii_lowercase();
                if !matches!(
                    kind.as_str(),
                    "object" | "string" | "integer" | "number" | "boolean" | "array"
                ) {
                    return Err(ProviderError::Unsupported(format!(
                        "unsupported schema type `{kind}`"
                    )));
                }
                out.insert("type".to_owned(), Value::String(kind));
            }
            "properties" => {
                let properties = value.as_object().ok_or_else(|| {
                    ProviderError::Unsupported("schema properties must be an object".to_owned())
                })?;
                let mut converted = Map::new();
                for (name, property) in properties {
                    converted.insert(name.clone(), convert_schema(property)?);
                }
                out.insert("properties".to_owned(), Value::Object(converted));
            }
            "required" => {
                let required = value.as_array().ok_or_else(|| {
                    ProviderError::Unsupported("schema required must be an array".to_owned())
                })?;
                if required.iter().any(|name| !name.is_string()) {
                    return Err(ProviderError::Unsupported(
                        "schema required entries must be strings".to_owned(),
                    ));
                }
                out.insert("required".to_owned(), value.clone());
            }
            "additionalProperties" => {
                if value != &Value::Bool(false) {
                    return Err(ProviderError::Unsupported(
                        "schema additionalProperties must be false".to_owned(),
                    ));
                }
            }
            "items" => {
                out.insert("items".to_owned(), convert_schema(value)?);
            }
            "enum" => {
                if !value.is_array() {
                    return Err(ProviderError::Unsupported(
                        "schema enum must be an array".to_owned(),
                    ));
                }
                out.insert("enum".to_owned(), value.clone());
            }
            "minimum" | "maximum" | "minLength" | "maxLength" | "minItems" | "maxItems" => {
                if !value.is_number() {
                    return Err(ProviderError::Unsupported(format!(
                        "schema `{key}` must be a number"
                    )));
                }
                out.insert(key.clone(), value.clone());
            }
            "description" => {
                if !value.is_string() {
                    return Err(ProviderError::Unsupported(
                        "schema description must be a string".to_owned(),
                    ));
                }
                out.insert("description".to_owned(), value.clone());
            }
            "default" => {
                out.insert("default".to_owned(), value.clone());
            }
            other => {
                return Err(ProviderError::Unsupported(format!(
                    "unsupported schema keyword `{other}`"
                )));
            }
        }
    }
    Ok(Value::Object(out))
}

pub(crate) fn api_endpoint(base: &Url, suffix: &str) -> Url {
    let mut url = base.clone();
    let base_path = base.path().trim_end_matches('/');
    url.set_path(&format!("{base_path}/{GEMINI_API_VERSION}/{suffix}"));
    url
}

/// Reject model identifiers that could change the request path.
pub(crate) fn validate_model_id(model: &str) -> Result<(), ProviderError> {
    if model.is_empty()
        || model.len() > 160
        || !model.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
    {
        return Err(ProviderError::BadUrl);
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    system_instruction: Option<WireContent>,
    contents: Vec<WireContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<WireTool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation_config: Option<WireGenerationConfig>,
}

#[derive(Serialize)]
struct WireContent {
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    parts: Vec<Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireTool {
    function_declarations: Vec<WireFunctionDeclaration>,
}

#[derive(Serialize)]
struct WireFunctionDeclaration {
    name: String,
    description: String,
    #[serde(rename = "parametersJsonSchema")]
    parameters: Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireGenerationConfig {
    max_output_tokens: u32,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WireChunk {
    #[serde(default)]
    candidates: Vec<WireCandidate>,
    #[serde(default)]
    usage_metadata: Option<WireUsage>,
    #[serde(default)]
    prompt_feedback: Option<WirePromptFeedback>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WireCandidate {
    #[serde(default)]
    content: Option<WireContentIn>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct WireContentIn {
    #[serde(default)]
    parts: Vec<Value>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WirePromptFeedback {
    #[serde(default)]
    block_reason: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
struct WireUsage {
    #[serde(default)]
    prompt_token_count: Option<u64>,
    #[serde(default)]
    cached_content_token_count: Option<u64>,
    #[serde(default)]
    candidates_token_count: Option<u64>,
    #[serde(default)]
    thoughts_token_count: Option<u64>,
    #[serde(default)]
    total_token_count: Option<u64>,
}

impl WireUsage {
    fn into_usage(self) -> Usage {
        self.merge_into(None)
    }

    fn merge_into(self, previous: Option<&Usage>) -> Usage {
        Usage {
            input: self
                .prompt_token_count
                .or_else(|| previous.and_then(|usage| usage.input)),
            cached_input: self
                .cached_content_token_count
                .or_else(|| previous.and_then(|usage| usage.cached_input)),
            cache_write_input: previous.and_then(|usage| usage.cache_write_input),
            output: self
                .candidates_token_count
                .or_else(|| previous.and_then(|usage| usage.output)),
            reasoning_output: self
                .thoughts_token_count
                .or_else(|| previous.and_then(|usage| usage.reasoning_output)),
            total: self
                .total_token_count
                .or_else(|| previous.and_then(|usage| usage.total)),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WireModelList {
    models: Vec<WireModel>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireModel {
    name: String,
    #[serde(default)]
    input_token_limit: Option<u32>,
    #[serde(default)]
    supported_generation_methods: Vec<String>,
}

struct StreamState {
    sse: BoxStream<'static, Result<eventsource_stream::Event, EventStreamError<ProviderError>>>,
    api_key: String,
    usage: Option<Usage>,
    finish: Option<String>,
    blocked: bool,
    accumulator: Accumulator,
    ended: bool,
    queue: VecDeque<Result<StreamEvent, ProviderError>>,
}

impl StreamState {
    fn handle_data(&mut self, data: &str) -> Result<(), ProviderError> {
        if data.trim().is_empty() {
            return Ok(());
        }
        if data.trim() == "[DONE]" {
            self.finish_stream()?;
            return Ok(());
        }
        let chunk: WireChunk = serde_json::from_str(data).map_err(|_| {
            ProviderError::Network("the response stream was not valid JSON".to_owned())
        })?;
        if let Some(error) = chunk.error {
            return Err(map_gemini_json_error(&error, &self.api_key));
        }
        if let Some(usage) = chunk.usage_metadata {
            self.merge_usage(usage);
        }
        if chunk
            .prompt_feedback
            .as_ref()
            .and_then(|feedback| feedback.block_reason.as_ref())
            .is_some()
        {
            self.blocked = true;
        }
        if let Some(candidate) = chunk.candidates.into_iter().next() {
            if let Some(content) = candidate.content {
                self.accumulator
                    .push_parts(&content.parts, &mut self.queue)?;
            }
            if let Some(finish) = candidate.finish_reason {
                self.finish = Some(finish);
            }
        }
        Ok(())
    }

    fn merge_usage(&mut self, usage: WireUsage) {
        let merged = usage.merge_into(self.usage.as_ref());
        self.usage = Some(merged.clone());
        self.queue.push_back(Ok(StreamEvent::Usage(merged)));
    }

    fn finish_stream(&mut self) -> Result<(), ProviderError> {
        if self.ended {
            return Ok(());
        }
        let stop = if self.blocked {
            StopReason::ContentFilter
        } else if let Some(finish) = self.finish.as_deref() {
            map_finish_reason(finish)
        } else {
            return Err(ProviderError::Network(
                "the response stream had no finish reason".to_owned(),
            ));
        };
        self.accumulator.finish_into(stop, &mut self.queue)?;
        self.ended = true;
        Ok(())
    }
}

#[derive(Default)]
struct Accumulator {
    calls: Vec<PendingCall>,
    explicit_signature: Option<String>,
    trailing_signature: Option<String>,
}

struct PendingCall {
    raw: Value,
    name: Option<String>,
    args: Option<Value>,
    id: Option<String>,
    partial: bool,
}

impl Accumulator {
    fn push_parts(
        &mut self,
        parts: &[Value],
        queue: &mut VecDeque<Result<StreamEvent, ProviderError>>,
    ) -> Result<(), ProviderError> {
        for part in parts {
            let signature = part_signature(part);
            if let Some(function_call) = part.get("functionCall") {
                if self.explicit_signature.is_none() {
                    self.explicit_signature = signature.map(str::to_owned);
                }
                let function_call = function_call.as_object().ok_or_else(|| {
                    ProviderError::Unsupported("a function call was not an object".to_owned())
                })?;
                let name = function_call
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned);
                let id = function_call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
                let args = function_call.get("args").cloned();
                let partial = function_call.get("willContinue").and_then(Value::as_bool)
                    == Some(true)
                    || function_call.contains_key("partialArgs");
                self.upsert(part.clone(), name, args, id, partial);
                continue;
            }
            let thought = part
                .get("thought")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(text) = part.get("text").and_then(Value::as_str)
                && !thought
                && !text.is_empty()
            {
                queue.push_back(Ok(StreamEvent::TextDelta(text.to_owned())));
            }
            if signature.is_some() {
                self.trailing_signature = signature.map(str::to_owned);
            }
        }
        Ok(())
    }

    fn upsert(
        &mut self,
        raw: Value,
        name: Option<String>,
        args: Option<Value>,
        id: Option<String>,
        partial: bool,
    ) {
        if let Some(id) = id.as_deref()
            && let Some(existing) = self
                .calls
                .iter_mut()
                .find(|call| call.id.as_deref() == Some(id))
        {
            merge_raw(&mut existing.raw, &raw);
            if name.is_some() {
                existing.name = name;
            }
            if args.is_some() {
                existing.args = merge_args(existing.args.take(), args);
            }
            existing.partial = partial;
            return;
        }
        self.calls.push(PendingCall {
            raw,
            name,
            args,
            id,
            partial,
        });
    }

    fn finish_into(
        &mut self,
        stop: StopReason,
        queue: &mut VecDeque<Result<StreamEvent, ProviderError>>,
    ) -> Result<(), ProviderError> {
        let truncated = matches!(stop, StopReason::MaxTokens);
        let blocked = matches!(stop, StopReason::ContentFilter);
        let signature = self
            .explicit_signature
            .take()
            .or(self.trailing_signature.take());
        let mut calls = Vec::new();
        for call in std::mem::take(&mut self.calls) {
            if blocked {
                continue;
            }
            let Some(name) = call.name else {
                if truncated {
                    continue;
                }
                return Err(ProviderError::Unsupported(
                    "a function call had no name".to_owned(),
                ));
            };
            if call.partial
                || (truncated
                    && call.args.as_ref().is_none_or(|args| {
                        args.is_null() || args.as_object().is_some_and(Map::is_empty)
                    }))
            {
                if truncated {
                    continue;
                }
                return Err(ProviderError::Unsupported(
                    "a function call was incomplete".to_owned(),
                ));
            }
            let mut raw = call.raw;
            set_part_signature(
                &mut raw,
                if calls.is_empty() {
                    signature.as_deref()
                } else {
                    None
                },
            );
            calls.push(ToolCall {
                id: call.id.unwrap_or_else(thalion_core::tool::new_tool_id),
                name,
                args: call.args.unwrap_or_else(|| json!({})),
                provider_state: Some(raw),
            });
        }
        let stop = if matches!(stop, StopReason::EndTurn) && !calls.is_empty() {
            StopReason::ToolUse
        } else {
            stop
        };
        for call in calls {
            queue.push_back(Ok(StreamEvent::ToolCall(call)));
        }
        queue.push_back(Ok(StreamEvent::Done(stop)));
        Ok(())
    }
}

fn merge_raw(target: &mut Value, source: &Value) {
    let (Some(target), Some(source)) = (target.as_object_mut(), source.as_object()) else {
        return;
    };
    for (key, value) in source {
        if key == "functionCall" {
            match (
                target.get_mut(key).and_then(Value::as_object_mut),
                value.as_object(),
            ) {
                (Some(target_call), Some(source_call)) => {
                    for (key, value) in source_call {
                        if key == "args" {
                            let merged =
                                merge_args(target_call.get(key).cloned(), Some(value.clone()));
                            if let Some(merged) = merged {
                                target_call.insert(key.clone(), merged);
                            }
                        } else {
                            target_call.insert(key.clone(), value.clone());
                        }
                    }
                }
                _ => {
                    target.insert(key.clone(), value.clone());
                }
            }
        } else {
            target.insert(key.clone(), value.clone());
        }
    }
}

fn merge_args(left: Option<Value>, right: Option<Value>) -> Option<Value> {
    match (left, right) {
        (Some(Value::Object(mut left)), Some(Value::Object(right))) => {
            for (key, value) in right {
                left.insert(key, value);
            }
            Some(Value::Object(left))
        }
        (_, Some(right)) => Some(right),
        (left, None) => left,
    }
}

#[cfg(test)]
mod tests;
