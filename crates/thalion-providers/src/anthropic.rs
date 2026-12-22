//! Anthropic Messages API provider.
//!
//! The provider speaks the official Messages API: the system prompt is a
//! top-level field, tool results travel back as `tool_result` blocks in a user
//! message, and streaming events are assembled into complete tool calls.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use eventsource_stream::{EventStreamError, Eventsource};
use futures::stream::{self, BoxStream, StreamExt};
use reqwest::{Client, Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thalion_core::provider::{
    CacheInputAccounting, ChatRequest, ModelCapabilities, ModelInfo, Provider, ProviderError,
    SelfCheckReport, StopReason, StreamEvent, ToolCall, Usage,
};
use thalion_core::session::{Message, Part, Role};
use thalion_core::store::{StoreError, thalion_home};
use thalion_core::tool::new_tool_id;
use time::OffsetDateTime;

use crate::catalog::{Continuation, MAX_PAGES, ModelCatalog, Page, collect_pages, read_page};
use crate::openai::{
    ErrorResponse, HttpRequest, HttpTransport, KeySource, KeyringSource, ProviderInitError,
    ProviderResponse, ReqwestTransport, SecretKey, endpoint_url, looks_context_overflow,
    looks_insufficient, map_http_error, normalize_base_url, normalized_timeout, retry_after,
    retryable,
};
use crate::registry::{CapabilityStore, Vendor, builtin, conservative_default};
use crate::selfcheck::{
    CACHE_PROBE_KEY, LONG_CONTEXT_PROBE_SYSTEM, STREAMING_PROBE_SYSTEM, TOOLS_PROBE_SYSTEM_PREFIX,
};

/// The official Anthropic API root. No relay or third-party address is built in.
pub const OFFICIAL_BASE_URL: &str = "https://api.anthropic.com";
/// The Messages API version sent with every request.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

const PROVIDER_ID: &str = "anthropic";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;

/// How to reach the official Anthropic API.
///
/// The API key is deliberately absent: it is read from the OS keyring when the
/// provider is created and never stored in configuration.
#[derive(Clone)]
pub struct AnthropicConfig {
    /// The API root. [`OFFICIAL_BASE_URL`] is the preset.
    pub base_url: String,
    /// The keyring service name, for example `thalion`.
    pub keyring_service: String,
    /// The keyring account name.
    pub keyring_account: String,
    /// Idle timeout for HTTP reads. The default is two minutes.
    pub timeout: Duration,
}

impl fmt::Debug for AnthropicConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AnthropicConfig")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl AnthropicConfig {
    /// Use the official Anthropic API.
    pub fn official(
        keyring_service: impl Into<String>,
        keyring_account: impl Into<String>,
    ) -> Self {
        Self {
            base_url: OFFICIAL_BASE_URL.to_owned(),
            keyring_service: keyring_service.into(),
            keyring_account: keyring_account.into(),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Use a specific API root. Tests and private gateways use this.
    pub fn with_base_url(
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

/// An Anthropic Messages API endpoint.
pub struct AnthropicProvider {
    transport: Arc<dyn HttpTransport>,
    base_url: Url,
    api_key: SecretKey,
    timeout: Duration,
    capabilities: CapabilityStore,
}

impl fmt::Debug for AnthropicProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AnthropicProvider")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl AnthropicProvider {
    /// Read the key from the OS keyring and create the provider.
    pub fn connect(config: AnthropicConfig) -> Result<Self, ProviderInitError> {
        Self::connect_in(config, &KeyringSource, &thalion_home())
    }

    pub(crate) fn connect_in(
        config: AnthropicConfig,
        source: &dyn KeySource,
        home: &std::path::Path,
    ) -> Result<Self, ProviderInitError> {
        let mut provider = Self::connect_with_source(config, source)?;
        let endpoint = endpoint_url(&provider.base_url, "messages");
        provider.capabilities =
            CapabilityStore::persisted(home, endpoint.as_str(), OffsetDateTime::now_utc)
                .map_err(|_| ProviderInitError::CapabilityStorage)?;
        Ok(provider)
    }

    pub(crate) fn connect_with_source(
        config: AnthropicConfig,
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
            Arc::new(ReqwestTransport::new(client)),
        )
    }

    #[cfg(test)]
    pub(crate) fn connect_with_source_and_transport(
        config: AnthropicConfig,
        source: &dyn KeySource,
        transport: Arc<dyn HttpTransport>,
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
        transport: Arc<dyn HttpTransport>,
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

    /// The connection test: fetch `/v1/models` with the models timeout.
    pub async fn test_connection(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.list_models().await
    }

    /// Discover chat models across bounded pages of the official models endpoint.
    pub async fn model_catalog(&self) -> Result<ModelCatalog, ProviderError> {
        collect_pages(self.timeout, MAX_PAGES, |cursor, timeout| {
            self.model_page(cursor, timeout, true)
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
        let baseline = builtin(Vendor::Anthropic, model).unwrap_or_else(conservative_default);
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
    pub fn clear_user_override(&self, model: impl Into<String>) -> Result<bool, StoreError> {
        self.capabilities.clear_override(&model.into())
    }

    fn endpoint(&self, suffix: &str) -> Url {
        endpoint_url(&self.base_url, suffix)
    }

    fn headers(&self, content_type: Option<&str>) -> Vec<(String, String)> {
        let mut headers = vec![
            ("x-api-key".to_owned(), self.api_key.expose().to_owned()),
            ("anthropic-version".to_owned(), ANTHROPIC_VERSION.to_owned()),
        ];
        if let Some(content_type) = content_type {
            headers.push(("content-type".to_owned(), content_type.to_owned()));
        }
        headers
    }

    async fn model_page(
        &self,
        cursor: Option<String>,
        timeout: Duration,
        paged: bool,
    ) -> Result<Page, ProviderError> {
        let mut url = self.endpoint("models");
        if paged {
            url.query_pairs_mut().append_pair("limit", "1000");
        }
        if let Some(cursor) = cursor {
            url.query_pairs_mut().append_pair("after_id", &cursor);
        }
        let mut headers = self.headers(None);
        headers.push(("accept".to_owned(), "application/json".to_owned()));
        let request = HttpRequest {
            method: Method::GET,
            url,
            headers,
            body: Vec::new(),
            timeout: Some(timeout),
        };
        let response = self.transport.send(request).await?;
        if !response.is_success() {
            let status = response.status();
            let body = self.read_error_body(response).await;
            return Err(map_http_error(status, &body));
        }
        let models: WireModels = read_page(response).await?;
        let parsed = models
            .data
            .into_iter()
            .map(|model| ModelInfo {
                context_window: model.max_input_tokens.or_else(|| {
                    builtin(Vendor::Anthropic, &model.id)
                        .map(|capabilities| capabilities.context_window)
                }),
                id: model.id,
            })
            .collect();
        Page {
            models: parsed,
            next: if models.has_more {
                models
                    .last_id
                    .map_or(Continuation::Unavailable, Continuation::Cursor)
            } else {
                Continuation::End
            },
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
        let capabilities = self.capabilities.resolve(Vendor::Anthropic, &request.model);
        let mut mode = RequestMode::for_request(&request, &capabilities);
        mode.streaming = streaming.unwrap_or(mode.streaming);
        let wire = build_request(request, mode);
        let body = serde_json::to_vec(&wire).map_err(|_| {
            ProviderError::Unsupported("the request could not be serialized".to_owned())
        })?;
        let url = self.endpoint("messages");
        let mut headers = self.headers(Some("application/json"));
        headers.push((
            "accept".to_owned(),
            if mode.streaming {
                "text/event-stream"
            } else {
                "application/json"
            }
            .to_owned(),
        ));
        let http_request = HttpRequest {
            method: Method::POST,
            url,
            headers,
            body,
            timeout: None,
        };
        let response = self.transport.send(http_request).await?;
        if !response.is_success() {
            let received = OffsetDateTime::now_utc();
            let status = response.status();
            let delay = response
                .retry_after()
                .and_then(|value| retry_after(value, received));
            let body = self.read_error_body(response).await;
            let error = map_http_error(status, &body);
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
            ProviderError::Network("the completion response was not JSON".to_owned())
        })?;
        if value.get("type").and_then(Value::as_str) == Some("error") {
            let event: WireEvent = serde_json::from_value(value).map_err(|_| {
                ProviderError::Network("the error response had an unexpected shape".to_owned())
            })?;
            let body = ErrorResponse::parse(body.as_bytes(), self.api_key.expose(), false);
            return Err(map_stream_error(event.error.as_ref(), body));
        }
        let message: WireResponse = serde_json::from_value(value).map_err(|_| {
            ProviderError::Network("the completion response had an unexpected shape".to_owned())
        })?;
        let stop_reason = message.stop_reason.ok_or_else(|| {
            ProviderError::Network("the completion response had no stop reason".to_owned())
        })?;
        let stop = map_stop_reason(&stop_reason);
        let truncated = is_truncated(&stop);
        let mut events = VecDeque::new();
        for block in message.content {
            match block.kind.as_str() {
                "text" => {
                    if let Some(text) = block.text
                        && !text.is_empty()
                    {
                        events.push_back(Ok(StreamEvent::TextDelta(text)));
                    }
                }
                "tool_use" => {
                    let name = match block.name.filter(|name| !name.is_empty()) {
                        Some(name) => name,
                        None if truncated => continue,
                        None => {
                            return Err(ProviderError::Unsupported(
                                "a tool call had no name".to_owned(),
                            ));
                        }
                    };
                    let args = match block.input.and_then(|value| match value {
                        Value::Object(fields) if !truncated || !fields.is_empty() => {
                            Some(Value::Object(fields))
                        }
                        _ => None,
                    }) {
                        Some(input) => input,
                        _ if truncated => continue,
                        _ => Value::Null,
                    };
                    events.push_back(Ok(StreamEvent::ToolCall(ToolCall {
                        id: block
                            .id
                            .filter(|id| !id.is_empty())
                            .unwrap_or_else(new_tool_id),
                        name,
                        args,
                        provider_state: None,
                    })));
                }
                _ => {}
            }
        }
        if let Some(usage) = message.usage {
            events.push_back(Ok(StreamEvent::Usage(usage.into_usage())));
        }
        events.push_back(Ok(StreamEvent::Done(stop)));
        Ok(Box::pin(stream::iter(events)))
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
            stop: None,
            blocks: BTreeMap::new(),
            started: false,
            tool_calls: Vec::new(),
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
                        if let Err(error) = state.handle_event(&event.data) {
                            state.queue.push_back(Err(error));
                            state.ended = true;
                        }
                    }
                    Some(Err(error)) => {
                        state
                            .queue
                            .push_back(Err(classify_stream_error(error, state.started)));
                        state.ended = true;
                    }
                    None => {
                        state.queue.push_back(Err(ProviderError::Network(
                            "the response stream ended before message_stop".to_owned(),
                        )));
                        state.ended = true;
                    }
                }
            }
        }))
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn capabilities(&self, model: &str) -> ModelCapabilities {
        self.capabilities.resolve(Vendor::Anthropic, model)
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(collect_pages(self.timeout, 1, |cursor, timeout| {
            self.model_page(cursor, timeout, false)
        })
        .await?
        .search(""))
    }

    fn cache_input_accounting(&self) -> CacheInputAccounting {
        CacheInputAccounting::Uncached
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

fn build_request(request: ChatRequest, mode: RequestMode) -> WireRequest {
    let system_text = request.system;
    let tools = if request.tools.is_empty() || !mode.tools {
        None
    } else {
        let mut tools = request.tools;
        tools.sort_by(|left, right| left.name.cmp(&right.name));
        let mut tools = tools
            .into_iter()
            .map(|tool| WireTool {
                name: tool.name,
                description: tool.description,
                input_schema: tool.schema,
                cache_control: None,
            })
            .collect::<Vec<_>>();
        if let Some(last) = tools.last_mut() {
            last.cache_control = Some(CACHE_EPHEMERAL);
        }
        Some(tools)
    };
    let system = (!system_text.is_empty()).then(|| {
        vec![WireSystemBlock {
            kind: "text",
            text: system_text,
            cache_control: Some(CACHE_EPHEMERAL),
        }]
    });
    let mut messages = wire_messages(&request.messages);
    if let Some(block) = messages
        .last_mut()
        .and_then(|message| message.content.last_mut())
    {
        block.set_cache_breakpoint();
    }
    if !request.dynamic_environment.is_empty() {
        let block = WireContent::Text {
            text: request.dynamic_environment,
            cache_control: None,
        };
        if let Some(last) = messages.last_mut().filter(|last| last.role == "user") {
            last.content.push(block);
        } else {
            messages.push(WireMessage {
                role: "user",
                content: vec![block],
            });
        }
    }
    WireRequest {
        model: request.model,
        max_tokens: request.max_output,
        system,
        messages,
        tools,
        stream: mode.streaming,
    }
}

#[cfg(debug_assertions)]
pub(crate) fn offline_eval_wire_body(
    request: ChatRequest,
    capabilities: ModelCapabilities,
) -> Result<Value, &'static str> {
    let mode = RequestMode::for_request(&request, &capabilities);
    serde_json::to_value(build_request(request, mode)).map_err(|_| "wire serialization failed")
}

fn wire_messages(messages: &[Message]) -> Vec<WireMessage> {
    let mut wire = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        match messages[index].role {
            Role::User => {
                let content = messages[index]
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::Text(text) if !text.is_empty() => Some(WireContent::Text {
                            text: text.clone(),
                            cache_control: None,
                        }),
                        Part::ToolResult {
                            tool_call_id,
                            content,
                            is_error,
                        } => Some(WireContent::ToolResult {
                            tool_use_id: tool_call_id.clone(),
                            content: content.clone(),
                            is_error: is_error.then_some(true),
                            cache_control: None,
                        }),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                if !content.is_empty() {
                    wire.push(WireMessage {
                        role: "user",
                        content,
                    });
                }
                index += 1;
            }
            Role::Assistant => {
                let content = messages[index]
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::Text(text) if !text.is_empty() => Some(WireContent::Text {
                            text: text.clone(),
                            cache_control: None,
                        }),
                        Part::ToolCall(call) => Some(WireContent::ToolUse {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            // Locally invalid arguments remain Null. The API requires
                            // an object when replaying the call alongside its error result.
                            input: call.args.as_object().cloned().unwrap_or_default(),
                            cache_control: None,
                        }),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                if !content.is_empty() {
                    wire.push(WireMessage {
                        role: "assistant",
                        content,
                    });
                }
                index += 1;
            }
            Role::Tool => {
                let mut content = Vec::new();
                while index < messages.len() && messages[index].role == Role::Tool {
                    for part in &messages[index].parts {
                        if let Part::ToolResult {
                            tool_call_id,
                            content: result,
                            is_error,
                        } = part
                        {
                            content.push(WireContent::ToolResult {
                                tool_use_id: tool_call_id.clone(),
                                content: result.clone(),
                                is_error: is_error.then_some(true),
                                cache_control: None,
                            });
                        }
                    }
                    index += 1;
                }
                if !content.is_empty() {
                    wire.push(WireMessage {
                        role: "user",
                        content,
                    });
                }
            }
        }
    }
    wire
}

#[derive(Serialize)]
struct WireRequest {
    model: String,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<Vec<WireSystemBlock>>,
    messages: Vec<WireMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<WireTool>>,
    stream: bool,
}

#[derive(Serialize)]
struct WireSystemBlock {
    #[serde(rename = "type")]
    kind: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<WireCacheControl>,
}

#[derive(Serialize)]
struct WireMessage {
    role: &'static str,
    content: Vec<WireContent>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireContent {
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<WireCacheControl>,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Map<String, Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<WireCacheControl>,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<WireCacheControl>,
    },
}

impl WireContent {
    fn set_cache_breakpoint(&mut self) {
        match self {
            Self::Text { cache_control, .. }
            | Self::ToolUse { cache_control, .. }
            | Self::ToolResult { cache_control, .. } => {
                *cache_control = Some(CACHE_EPHEMERAL);
            }
        }
    }
}

#[derive(Serialize)]
struct WireTool {
    name: String,
    description: String,
    input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<WireCacheControl>,
}

#[derive(Debug, Clone, Copy, Serialize)]
struct WireCacheControl {
    #[serde(rename = "type")]
    kind: &'static str,
}

const CACHE_EPHEMERAL: WireCacheControl = WireCacheControl { kind: "ephemeral" };

#[derive(Deserialize)]
struct WireModels {
    data: Vec<WireModel>,
    #[serde(default)]
    has_more: bool,
    last_id: Option<String>,
}

#[derive(Deserialize)]
struct WireModel {
    id: String,
    max_input_tokens: Option<u32>,
}

#[derive(Deserialize)]
struct WireEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    message: Option<WireStartMessage>,
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    content_block: Option<WireContentBlock>,
    #[serde(default)]
    delta: Option<WireDelta>,
    #[serde(default)]
    usage: Option<WireUsage>,
    #[serde(default)]
    error: Option<WireError>,
}

#[derive(Deserialize)]
struct WireStartMessage {
    #[serde(default)]
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct WireDelta {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    partial_json: Option<String>,
    #[serde(default)]
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
struct WireContentBlock {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    input: Option<Value>,
}

#[derive(Deserialize)]
struct WireError {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct WireResponse {
    #[serde(default)]
    content: Vec<WireContentBlock>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    usage: Option<WireUsage>,
}

#[derive(Deserialize, Default)]
struct WireUsage {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
}

impl WireUsage {
    fn into_usage(self) -> Usage {
        self.merge_into(None)
    }

    fn merge_into(self, previous: Option<&Usage>) -> Usage {
        Usage {
            input: self
                .input_tokens
                .or_else(|| previous.and_then(|usage| usage.input)),
            cached_input: self
                .cache_read_input_tokens
                .or_else(|| previous.and_then(|usage| usage.cached_input)),
            cache_write_input: self
                .cache_creation_input_tokens
                .or_else(|| previous.and_then(|usage| usage.cache_write_input)),
            output: self
                .output_tokens
                .or_else(|| previous.and_then(|usage| usage.output)),
            reasoning_output: previous.and_then(|usage| usage.reasoning_output),
            total: previous.and_then(|usage| usage.total),
        }
    }
}

struct PendingToolCall {
    id: String,
    name: Option<String>,
    args: Option<Value>,
    empty_arguments: bool,
}

enum Block {
    Text,
    ToolUse {
        id: Option<String>,
        name: Option<String>,
        initial_input: Option<Value>,
        json: String,
    },
    Other,
}

struct StreamState {
    sse: BoxStream<'static, Result<eventsource_stream::Event, EventStreamError<ProviderError>>>,
    api_key: String,
    usage: Option<Usage>,
    stop: Option<StopReason>,
    blocks: BTreeMap<u32, Block>,
    started: bool,
    tool_calls: Vec<PendingToolCall>,
    ended: bool,
    queue: VecDeque<Result<StreamEvent, ProviderError>>,
}

impl StreamState {
    fn handle_event(&mut self, data: &str) -> Result<(), ProviderError> {
        let event: WireEvent = serde_json::from_str(data).map_err(|_| {
            ProviderError::Network("the response stream was not valid JSON".to_owned())
        })?;
        match event.kind.as_str() {
            "message_start" => {
                if self.started {
                    return Err(incomplete_stream());
                }
                let message = event.message.ok_or_else(incomplete_stream)?;
                self.started = true;
                if let Some(usage) = message.usage {
                    self.merge_usage(usage);
                }
            }
            "content_block_start" => {
                let index = event.index.ok_or_else(incomplete_stream)?;
                if !self.started || self.blocks.contains_key(&index) {
                    return Err(incomplete_stream());
                }
                self.start_block(index, event.content_block.ok_or_else(incomplete_stream)?);
            }
            "content_block_delta" => {
                let index = event.index.ok_or_else(incomplete_stream)?;
                if !self.blocks.contains_key(&index) {
                    return Err(incomplete_stream());
                }
                self.block_delta(index, event.delta.ok_or_else(incomplete_stream)?)?;
            }
            "content_block_stop" => {
                self.stop_block(event.index.ok_or_else(incomplete_stream)?)?;
            }
            "message_delta" => {
                if !self.started {
                    return Err(incomplete_stream());
                }
                if let Some(delta) = event.delta
                    && let Some(reason) = delta.stop_reason
                {
                    self.stop = Some(map_stop_reason(&reason));
                }
                if let Some(usage) = event.usage {
                    self.merge_usage(usage);
                }
            }
            "message_stop" => self.finish()?,
            "error" => {
                let body = ErrorResponse::parse(data.as_bytes(), &self.api_key, false);
                let error = map_stream_error(event.error.as_ref(), body);
                // A message can start without producing a public Usage or TextDelta.
                // The Agent must not replay a request already being processed.
                if self.started
                    && matches!(
                        error,
                        ProviderError::RateLimited | ProviderError::Http(500..=599, _)
                    )
                {
                    return Err(ProviderError::Network(
                        "the provider interrupted the message".into(),
                    ));
                }
                return Err(error);
            }
            _ => {}
        }
        Ok(())
    }

    fn merge_usage(&mut self, usage: WireUsage) {
        let merged = usage.merge_into(self.usage.as_ref());
        self.usage = Some(merged.clone());
        self.queue.push_back(Ok(StreamEvent::Usage(merged)));
    }

    fn start_block(&mut self, index: u32, block: WireContentBlock) {
        match block.kind.as_str() {
            "text" => {
                if let Some(text) = block.text
                    && !text.is_empty()
                {
                    self.queue.push_back(Ok(StreamEvent::TextDelta(text)));
                }
                self.blocks.insert(index, Block::Text);
            }
            "tool_use" => {
                self.blocks.insert(
                    index,
                    Block::ToolUse {
                        id: block.id,
                        name: block.name,
                        initial_input: block.input,
                        json: String::new(),
                    },
                );
            }
            _ => {
                self.blocks.insert(index, Block::Other);
            }
        }
    }

    fn block_delta(&mut self, index: u32, delta: WireDelta) -> Result<(), ProviderError> {
        if matches!(self.blocks.get(&index), Some(Block::Other)) {
            return Ok(());
        }
        match delta.kind.as_deref() {
            Some("text_delta") => {
                if !matches!(self.blocks.get(&index), Some(Block::Text)) {
                    return Err(incomplete_stream());
                }
                let text = delta.text.ok_or_else(incomplete_stream)?;
                if !text.is_empty() {
                    self.queue.push_back(Ok(StreamEvent::TextDelta(text)));
                }
            }
            Some("input_json_delta") => {
                let Some(Block::ToolUse { json, .. }) = self.blocks.get_mut(&index) else {
                    return Err(incomplete_stream());
                };
                json.push_str(&delta.partial_json.ok_or_else(incomplete_stream)?);
            }
            _ => {}
        }
        Ok(())
    }

    fn stop_block(&mut self, index: u32) -> Result<(), ProviderError> {
        if let Block::ToolUse {
            id,
            name,
            initial_input,
            json,
        } = self.blocks.remove(&index).ok_or_else(incomplete_stream)?
        {
            let empty_json = json.trim().is_empty();
            let initial_input = initial_input.filter(Value::is_object);
            let empty_arguments = empty_json
                && initial_input
                    .as_ref()
                    .is_none_or(|value| value.as_object().is_some_and(|object| object.is_empty()));
            let args = if empty_json {
                initial_input
            } else {
                serde_json::from_str::<Value>(&json)
                    .ok()
                    .filter(Value::is_object)
            };
            self.tool_calls.push(PendingToolCall {
                id: id.filter(|id| !id.is_empty()).unwrap_or_else(new_tool_id),
                name: name.filter(|name| !name.is_empty()),
                args,
                empty_arguments,
            });
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), ProviderError> {
        if !self.started || !self.blocks.is_empty() {
            return Err(incomplete_stream());
        }
        let stop = self.stop.take().ok_or_else(incomplete_stream)?;
        let truncated = is_truncated(&stop);
        if !truncated && self.tool_calls.iter().any(|call| call.name.is_none()) {
            return Err(ProviderError::Unsupported("a tool call had no name".into()));
        }
        for call in std::mem::take(&mut self.tool_calls) {
            let Some(name) = call.name else {
                continue;
            };
            if truncated && call.empty_arguments {
                continue;
            }
            let args = match call.args {
                Some(args) => args,
                None if truncated => continue,
                None => Value::Null,
            };
            self.queue.push_back(Ok(StreamEvent::ToolCall(ToolCall {
                id: call.id,
                name,
                args,
                provider_state: None,
            })));
        }
        self.queue.push_back(Ok(StreamEvent::Done(stop)));
        self.ended = true;
        Ok(())
    }
}

fn incomplete_stream() -> ProviderError {
    ProviderError::Network("the provider sent an incomplete message".into())
}

fn is_truncated(stop: &StopReason) -> bool {
    matches!(stop, StopReason::MaxTokens)
        || matches!(stop, StopReason::Other(reason) if reason == "model_context_window_exceeded")
}

fn classify_stream_error(error: EventStreamError<ProviderError>, started: bool) -> ProviderError {
    match error {
        EventStreamError::Transport(ProviderError::Timeout) if !started => ProviderError::Timeout,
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

fn map_stream_error(error: Option<&WireError>, body: ErrorResponse) -> ProviderError {
    let kind = error.map(|error| error.kind.as_str()).unwrap_or_default();
    match kind {
        _ if looks_context_overflow(&body.classification) => ProviderError::ContextOverflow,
        "authentication_error" | "permission_error" => ProviderError::InvalidKey,
        "billing_error" => ProviderError::InsufficientBalance,
        _ if looks_insufficient(&body.classification) => ProviderError::InsufficientBalance,
        "rate_limit_error" => ProviderError::RateLimited,
        "request_timeout_error" => ProviderError::Timeout,
        "overloaded_error" => ProviderError::Http(529, body.detail),
        "api_error" => ProviderError::Http(500, body.detail),
        "invalid_request_error" => ProviderError::Http(400, body.detail),
        "not_found_error" => ProviderError::BadUrl,
        _ => ProviderError::Network("the provider returned an unknown error".into()),
    }
}

pub(crate) fn map_stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" | "stop_sequence" => StopReason::EndTurn,
        "max_tokens" => StopReason::MaxTokens,
        "tool_use" => StopReason::ToolUse,
        "refusal" => StopReason::ContentFilter,
        other => StopReason::Other(other.to_owned()),
    }
}

#[cfg(test)]
mod tests;
