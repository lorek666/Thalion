//! OpenAI-compatible provider.
//!
//! The default relay is an OpenAI-compatible endpoint. This module only
//! speaks that wire protocol; it does not contain vendor-specific branches.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use eventsource_stream::{EventStreamError, Eventsource};
use futures::stream::{self, BoxStream, StreamExt};
use reqwest::{Client, Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thalion_core::provider::{
    CapabilitySource, ChatRequest, ModelCapabilities, ModelInfo, Provider, ProviderError,
    SelfCheckItem, SelfCheckKind, SelfCheckReport, StopReason, StreamEvent, ToolCall, ToolSpec,
    Usage,
};
use thalion_core::session::{Message, Part, Role};
use time::macros::format_description;
use time::{OffsetDateTime, PrimitiveDateTime};

const PROVIDER_ID: &str = "openai-compatible";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
const MODELS_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;
const MAX_ERROR_DETAIL_CHARS: usize = 512;
const LONG_CONTEXT_TARGET_TOKENS: u32 = 32_000;
const LONG_CONTEXT_MARKER: &str = "THALION-LONG-CONTEXT-MARKER-7F3A";
const TOOLS_MARKER: &str = "thalion-tools-ok";
const CACHE_PREFIX_LINE_COUNT: usize = 96;
const LONG_CONTEXT_REPEATS: usize = 1_600;

static GENERATED_TOOL_CALL: AtomicU64 = AtomicU64::new(1);

/// How to reach one OpenAI-compatible relay.
///
/// The API key is deliberately absent: it is read from the OS keyring when
/// the provider is created and never stored in configuration.
#[derive(Debug, Clone)]
pub struct OpenAiCompatibleConfig {
    /// The relay root, with or without a trailing `/v1`.
    pub base_url: String,
    /// The keyring service name, for example `thalion`.
    pub keyring_service: String,
    /// The keyring account name. A user can keep one account per relay.
    pub keyring_account: String,
    /// Idle timeout for HTTP reads. The default is two minutes.
    pub timeout: Duration,
}

impl OpenAiCompatibleConfig {
    pub fn new(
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

/// Why an API key could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    #[error("the OS keyring is not available on this platform")]
    UnsupportedPlatform,
    #[error("no API key is stored for this service and account")]
    MissingKey,
    #[error("the OS keyring could not be read")]
    Unavailable,
}

/// Why a provider could not be created.
#[derive(Debug, thiserror::Error)]
pub enum ProviderInitError {
    #[error("the base URL is not a valid endpoint")]
    BadUrl,
    #[error("the API key could not be loaded from the keyring")]
    Credential(#[source] CredentialError),
    #[error("the API key stored in the keyring is empty")]
    EmptyKey,
    #[error("the HTTP client could not be created")]
    Client(#[source] reqwest::Error),
}

impl From<CredentialError> for ProviderInitError {
    fn from(error: CredentialError) -> Self {
        Self::Credential(error)
    }
}

#[derive(Clone)]
struct SecretKey(String);

impl SecretKey {
    #[cfg(any(target_os = "macos", test))]
    fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    fn expose(&self) -> &str {
        &self.0
    }

    fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretKey([redacted])")
    }
}

trait KeySource {
    fn load(&self, service: &str, account: &str) -> Result<SecretKey, CredentialError>;
}

struct KeyringSource;

impl KeySource for KeyringSource {
    fn load(&self, service: &str, account: &str) -> Result<SecretKey, CredentialError> {
        #[cfg(target_os = "macos")]
        {
            let entry = keyring::Entry::new(service, account).map_err(map_keyring_error)?;
            let secret = entry.get_password().map_err(map_keyring_error)?;
            Ok(SecretKey::new(secret))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (service, account);
            Err(CredentialError::UnsupportedPlatform)
        }
    }
}

#[cfg(target_os = "macos")]
fn map_keyring_error(error: keyring::Error) -> CredentialError {
    match error {
        keyring::Error::NoEntry => CredentialError::MissingKey,
        _ => CredentialError::Unavailable,
    }
}

/// An OpenAI-compatible endpoint.
pub struct OpenAiCompatibleProvider {
    transport: Arc<dyn HttpTransport>,
    base_url: Url,
    api_key: SecretKey,
    timeout: Duration,
    capabilities: CapabilityStore,
}

impl fmt::Debug for OpenAiCompatibleProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiCompatibleProvider")
            .field("base_url", &self.base_url.as_str())
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl OpenAiCompatibleProvider {
    /// Read the key from the OS keyring and create the provider.
    pub fn connect(config: OpenAiCompatibleConfig) -> Result<Self, ProviderInitError> {
        Self::connect_with_source(config, &KeyringSource)
    }

    fn connect_with_source(
        config: OpenAiCompatibleConfig,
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
            Arc::new(ReqwestTransport { client }),
        )
    }

    #[cfg(test)]
    fn connect_with_source_and_transport(
        config: OpenAiCompatibleConfig,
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
            capabilities: CapabilityStore::default(),
        })
    }

    /// The connection test: fetch `/v1/models` with the models timeout.
    pub async fn test_connection(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.fetch_models().await
    }

    /// Run the four compatibility checks in a fixed order.
    pub async fn run_self_check(&self, model: &str) -> SelfCheckReport {
        let tools = self.check_tools(model).await;
        let streaming = self.check_streaming(model).await;
        let long_context = self.check_long_context(model).await;
        let prompt_cache = self.check_prompt_cache(model).await;
        let items = vec![
            self_check_item(SelfCheckKind::Tools, tools),
            self_check_item(SelfCheckKind::Streaming, streaming),
            self_check_item(SelfCheckKind::LongContext, long_context),
            self_check_item(SelfCheckKind::PromptCache, prompt_cache),
        ];
        self.apply_self_check(model, &items);
        SelfCheckReport { items }
    }

    /// A user override wins over self-check and built-in capabilities.
    pub fn set_user_override(&self, model: impl Into<String>, mut capabilities: ModelCapabilities) {
        capabilities.source = CapabilitySource::UserOverride;
        match self.capabilities.overrides.write() {
            Ok(mut overrides) => {
                overrides.insert(model.into(), capabilities);
            }
            Err(poisoned) => {
                poisoned.into_inner().insert(model.into(), capabilities);
            }
        }
    }

    async fn fetch_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let url = endpoint_url(&self.base_url, "models");
        let timeout = self.timeout.min(MODELS_TIMEOUT);
        let request = HttpRequest::get(url, self.authorization(), Some(timeout));
        let response = self.transport.send(request).await?;
        if !response.is_success() {
            let status = response.status();
            let body = self.read_error_body(response).await;
            return Err(match body {
                Ok(body) => map_http_error(status, &body),
                Err(error) => error,
            });
        }
        let body = response.text().await?;
        let models: WireModels = serde_json::from_str(&body)
            .map_err(|_| ProviderError::Network("the model list was not valid JSON".to_owned()))?;
        Ok(parse_models(models))
    }

    fn authorization(&self) -> String {
        format!("Bearer {}", self.api_key.expose())
    }

    async fn read_error_body(
        &self,
        response: ProviderResponse,
    ) -> Result<ErrorResponse, ProviderError> {
        let mut body = Vec::new();
        let mut chunks = response.byte_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            let remaining = MAX_ERROR_BODY_BYTES.saturating_sub(body.len());
            if chunk.len() > remaining {
                body.extend_from_slice(&chunk[..remaining]);
                return Ok(ErrorResponse::parse(&body, self.api_key.expose(), true));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(ErrorResponse::parse(&body, self.api_key.expose(), false))
    }

    async fn open_stream(
        &self,
        request: ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let capabilities = self.resolve_capabilities(&request.model);
        self.open_stream_with_mode(request, RequestMode::from_capabilities(&capabilities))
            .await
    }

    async fn open_stream_with_mode(
        &self,
        request: ChatRequest,
        mode: RequestMode,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let wire = build_request(request, mode);
        let body = serde_json::to_vec(&wire).map_err(|_| {
            ProviderError::Unsupported("the request could not be serialized".to_owned())
        })?;
        let url = endpoint_url(&self.base_url, "chat/completions");
        let http_request = HttpRequest::post(
            url,
            vec![
                ("Content-Type".to_owned(), "application/json".to_owned()),
                ("Authorization".to_owned(), self.authorization()),
            ],
            body,
        );
        let response = self.transport.send(http_request).await?;
        if !response.is_success() {
            let received = OffsetDateTime::now_utc();
            let status = response.status();
            let delay = response
                .retry_after()
                .and_then(|value| retry_after(value, received));
            let body = self.read_error_body(response).await;
            let error = match body {
                Ok(body) => map_http_error(status, &body),
                Err(error) => return Err(error),
            };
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
        if let Some(error) = value.get("error")
            && !error.is_null()
        {
            return Err(map_http_error(
                200,
                &ErrorResponse::parse(body.as_bytes(), self.api_key.expose(), false),
            ));
        }
        let completion: WireCompletion = serde_json::from_value(value).map_err(|_| {
            ProviderError::Network("the completion response had an unexpected shape".to_owned())
        })?;
        let choice = completion.choices.into_iter().next().ok_or_else(|| {
            ProviderError::Network("the completion response had no choices".to_owned())
        })?;

        let finish_reason = choice.finish_reason.clone().ok_or_else(|| {
            ProviderError::Network("the completion response had no finish reason".to_owned())
        })?;
        if choice.message.is_none() {
            return Err(ProviderError::Network(
                "the completion response had no message".to_owned(),
            ));
        }
        let truncated = matches!(
            map_finish_reason(Some(finish_reason.clone())),
            StopReason::MaxTokens
        );
        let mut events = VecDeque::new();
        if let Some(message) = choice.message {
            if let Some(content) = message.content
                && !content.is_empty()
            {
                events.push_back(Ok(StreamEvent::TextDelta(content)));
            }
            if let Some(tool_calls) = message.tool_calls {
                for tool_call in tool_calls {
                    if let Some(tool_call) = parse_response_tool_call(tool_call, truncated)? {
                        events.push_back(Ok(StreamEvent::ToolCall(tool_call)));
                    }
                }
            }
        }
        if let Some(usage) = completion.usage {
            events.push_back(Ok(StreamEvent::Usage(usage.into_usage())));
        }
        events.push_back(Ok(StreamEvent::Done(map_finish_reason(Some(
            finish_reason,
        )))));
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
            tool_calls: BTreeMap::new(),
            next_tool_index: 0,
            usage: None,
            stop: None,
            tools_flushed: false,
            emitted_tool_call: false,
            done_queued: false,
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
                        if event.data.trim() == "[DONE]" {
                            if state.stop.is_some() {
                                state.finish();
                            } else {
                                state.ended = true;
                                state.queue.push_back(Err(ProviderError::Network(
                                    "the completion stream ended before a finish marker".to_owned(),
                                )));
                            }
                            continue;
                        }
                        if let Err(error) = state.handle_event(&event.data) {
                            state.queue.push_back(Err(error));
                            state.ended = true;
                        }
                    }
                    Some(Err(error)) => {
                        state.queue.push_back(Err(classify_sse_error(error)));
                        state.ended = true;
                    }
                    None => {
                        if state.stop.is_some() {
                            state.finish();
                        } else {
                            state.ended = true;
                            state.queue.push_back(Err(ProviderError::Network(
                                "the completion stream ended before a finish marker".to_owned(),
                            )));
                        }
                    }
                }
            }
        }))
    }

    async fn check_tools(&self, model: &str) -> bool {
        let request = ChatRequest {
            model: model.to_owned(),
            system: format!(
                "You are a tool-call compatibility probe. Call the echo tool with text exactly `{TOOLS_MARKER}`."
            ),
            messages: vec![user_message(format!(
                "Call echo with text exactly `{TOOLS_MARKER}`."
            ))],
            tools: vec![ToolSpec {
                name: "echo".to_owned(),
                description: "Return the supplied text unchanged.".to_owned(),
                schema: json!({
                    "type": "object",
                    "properties": {"text": {"type": "string"}},
                    "required": ["text"],
                    "additionalProperties": false
                }),
            }],
            max_output: 128,
            cache_key: None,
        };
        let mut events = match self
            .open_stream_with_mode(
                request,
                RequestMode {
                    streaming: false,
                    tools: true,
                    prompt_cache: false,
                },
            )
            .await
        {
            Ok(events) => events,
            Err(_) => return false,
        };
        while let Some(event) = events.next().await {
            match event {
                Ok(StreamEvent::ToolCall(call))
                    if call.name == "echo"
                        && call.args.get("text").and_then(Value::as_str) == Some(TOOLS_MARKER) =>
                {
                    return true;
                }
                Err(_) => return false,
                _ => {}
            }
        }
        false
    }

    async fn check_streaming(&self, model: &str) -> bool {
        let request = ChatRequest {
            model: model.to_owned(),
            system: "Reply with two short lines.".to_owned(),
            messages: vec![user_message("Count from one to five.".to_owned())],
            tools: Vec::new(),
            max_output: 32,
            cache_key: None,
        };
        let mut events = match self
            .open_stream_with_mode(
                request,
                RequestMode {
                    streaming: true,
                    tools: false,
                    prompt_cache: false,
                },
            )
            .await
        {
            Ok(events) => events,
            Err(_) => return false,
        };
        let mut deltas = 0;
        while let Some(event) = events.next().await {
            match event {
                Ok(StreamEvent::TextDelta(_)) => {
                    deltas += 1;
                    if deltas >= 2 {
                        return true;
                    }
                }
                Err(_) => return false,
                _ => {}
            }
        }
        false
    }

    async fn check_long_context(&self, model: &str) -> bool {
        let request = ChatRequest {
            model: model.to_owned(),
            system: "Follow the user's final instruction exactly.".to_owned(),
            messages: vec![user_message(format!(
                "{}\n\nThe verification marker is {LONG_CONTEXT_MARKER}. Reply with exactly that marker and nothing else.",
                long_context_filler()
            ))],
            tools: Vec::new(),
            max_output: 32,
            cache_key: None,
        };
        let mut events = match self
            .open_stream_with_mode(
                request,
                RequestMode {
                    streaming: false,
                    tools: false,
                    prompt_cache: false,
                },
            )
            .await
        {
            Ok(events) => events,
            Err(_) => return false,
        };
        let mut text = String::new();
        while let Some(event) = events.next().await {
            match event {
                Ok(StreamEvent::TextDelta(delta)) => text.push_str(&delta),
                Ok(StreamEvent::Done(_)) => break,
                Err(_) => return false,
                _ => {}
            }
        }
        text.trim() == LONG_CONTEXT_MARKER
    }

    async fn check_prompt_cache(&self, model: &str) -> bool {
        let prefix = cache_prefix();
        if self
            .sample_usage(
                model,
                &prefix,
                "Reply with OK.",
                RequestMode {
                    streaming: false,
                    tools: false,
                    prompt_cache: true,
                },
            )
            .await
            .is_err()
        {
            return false;
        }
        match self
            .sample_usage(
                model,
                &prefix,
                "Reply with OK.",
                RequestMode {
                    streaming: false,
                    tools: false,
                    prompt_cache: true,
                },
            )
            .await
        {
            Ok(usage) => usage.cached_input > 0,
            Err(_) => false,
        }
    }

    async fn sample_usage(
        &self,
        model: &str,
        system: &str,
        user: &str,
        mode: RequestMode,
    ) -> Result<Usage, ProviderError> {
        let request = ChatRequest {
            model: model.to_owned(),
            system: system.to_owned(),
            messages: vec![user_message(user.to_owned())],
            tools: Vec::new(),
            max_output: 8,
            cache_key: mode
                .prompt_cache
                .then(|| "thalion-self-check-cache".to_owned()),
        };
        let mut events = self.open_stream_with_mode(request, mode).await?;
        let mut usage = None;
        while let Some(event) = events.next().await {
            match event {
                Ok(StreamEvent::Usage(reported)) => usage = Some(reported),
                Err(error) => return Err(error),
                _ => {}
            }
        }
        usage.ok_or_else(|| {
            ProviderError::Unsupported("the provider did not report token usage".to_owned())
        })
    }

    fn apply_self_check(&self, model: &str, items: &[SelfCheckItem]) {
        let mut capabilities = self.self_check_base(model);
        for item in items {
            match item.kind {
                SelfCheckKind::Tools => capabilities.tools = item.passed,
                SelfCheckKind::Streaming => capabilities.streaming = item.passed,
                SelfCheckKind::LongContext => {
                    if !item.passed {
                        capabilities.context_window =
                            capabilities.context_window.min(LONG_CONTEXT_TARGET_TOKENS);
                    }
                }
                SelfCheckKind::PromptCache => capabilities.prompt_cache = item.passed,
            }
        }
        capabilities.source = CapabilitySource::SelfCheck;
        match self.capabilities.self_checked.write() {
            Ok(mut checked) => {
                checked.insert(model.to_owned(), capabilities);
            }
            Err(poisoned) => {
                poisoned.into_inner().insert(model.to_owned(), capabilities);
            }
        }
    }

    fn self_check_base(&self, model: &str) -> ModelCapabilities {
        builtin_capabilities(model).unwrap_or_else(conservative_default)
    }

    fn resolve_capabilities(&self, model: &str) -> ModelCapabilities {
        if let Some(capabilities) = match self.capabilities.overrides.read() {
            Ok(overrides) => overrides.get(model).cloned(),
            Err(poisoned) => poisoned.into_inner().get(model).cloned(),
        } {
            return capabilities;
        }
        match self.capabilities.self_checked.read() {
            Ok(checked) => checked
                .get(model)
                .cloned()
                .unwrap_or_else(|| self.self_check_base(model)),
            Err(poisoned) => poisoned
                .into_inner()
                .get(model)
                .cloned()
                .unwrap_or_else(|| self.self_check_base(model)),
        }
    }
}

struct HttpRequest {
    method: Method,
    url: Url,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    timeout: Option<Duration>,
}

impl HttpRequest {
    fn get(url: Url, authorization: String, timeout: Option<Duration>) -> Self {
        Self {
            method: Method::GET,
            url,
            headers: vec![("Authorization".to_owned(), authorization)],
            body: Vec::new(),
            timeout,
        }
    }

    fn post(url: Url, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        Self {
            method: Method::POST,
            url,
            headers,
            body,
            timeout: None,
        }
    }
}

#[async_trait]
trait HttpTransport: Send + Sync {
    async fn send(&self, request: HttpRequest) -> Result<ProviderResponse, ProviderError>;
}

struct ReqwestTransport {
    client: Client,
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn send(&self, request: HttpRequest) -> Result<ProviderResponse, ProviderError> {
        let mut builder = self.client.request(request.method, request.url);
        if let Some(timeout) = request.timeout {
            builder = builder.timeout(timeout);
        }
        for (name, value) in request.headers {
            if name.eq_ignore_ascii_case("authorization")
                && let Ok(mut header) = value.parse::<reqwest::header::HeaderValue>()
            {
                header.set_sensitive(true);
                builder = builder.header(name, header);
                continue;
            }
            builder = builder.header(name, value);
        }
        let response = builder
            .body(request.body)
            .send()
            .await
            .map_err(classify_reqwest_error)?;
        Ok(ProviderResponse::Http(response))
    }
}

enum ProviderResponse {
    Http(reqwest::Response),
    #[cfg(test)]
    Mock(MockResponseData),
}

#[cfg(test)]
struct MockResponseData {
    status: u16,
    content_type: Option<String>,
    body: Vec<u8>,
    chunk_size: usize,
}

impl ProviderResponse {
    fn status(&self) -> u16 {
        match self {
            Self::Http(response) => response.status().as_u16(),
            #[cfg(test)]
            Self::Mock(response) => response.status,
        }
    }

    fn is_success(&self) -> bool {
        (200..300).contains(&self.status())
    }

    fn retry_after(&self) -> Option<&str> {
        match self {
            Self::Http(response) => response
                .headers()
                .get(reqwest::header::RETRY_AFTER)?
                .to_str()
                .ok(),
            #[cfg(test)]
            Self::Mock(_) => None,
        }
    }

    fn content_type(&self) -> Option<&str> {
        match self {
            Self::Http(response) => response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok()),
            #[cfg(test)]
            Self::Mock(response) => response.content_type.as_deref(),
        }
    }

    async fn text(self) -> Result<String, ProviderError> {
        let bytes = match self {
            Self::Http(response) => response
                .bytes()
                .await
                .map_err(classify_reqwest_error)?
                .to_vec(),
            #[cfg(test)]
            Self::Mock(response) => response.body,
        };
        String::from_utf8(bytes).map_err(|_| {
            ProviderError::Network("the provider response was not valid UTF-8".to_owned())
        })
    }

    fn byte_stream(self) -> BoxStream<'static, Result<Vec<u8>, ProviderError>> {
        match self {
            Self::Http(response) => Box::pin(response.bytes_stream().map(|item| {
                item.map(|bytes| bytes.to_vec())
                    .map_err(classify_reqwest_error)
            })),
            #[cfg(test)]
            Self::Mock(response) => {
                let chunk_size = response.chunk_size.max(1);
                let chunks = response
                    .body
                    .chunks(chunk_size)
                    .map(|chunk| Ok(chunk.to_vec()))
                    .collect::<Vec<_>>();
                Box::pin(stream::iter(chunks))
            }
        }
    }

    #[cfg(test)]
    fn mock(status: u16, content_type: impl Into<String>, body: Vec<u8>) -> Self {
        Self::Mock(MockResponseData {
            status,
            content_type: Some(content_type.into()),
            body,
            chunk_size: 64,
        })
    }

    #[cfg(test)]
    fn mock_json(status: u16, body: Value) -> Self {
        Self::mock(status, "application/json", body.to_string().into_bytes())
    }

    #[cfg(test)]
    fn mock_sse(body: impl Into<String>) -> Self {
        Self::mock(200, "text/event-stream", body.into().into_bytes())
    }
}

#[async_trait]
impl Provider for OpenAiCompatibleProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn capabilities(&self, model: &str) -> ModelCapabilities {
        self.resolve_capabilities(model)
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.fetch_models().await
    }

    async fn self_check(&self, model: &str) -> SelfCheckReport {
        self.run_self_check(model).await
    }

    async fn stream(
        &self,
        request: ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        self.open_stream(request).await
    }
}

#[derive(Default)]
struct CapabilityStore {
    self_checked: RwLock<HashMap<String, ModelCapabilities>>,
    overrides: RwLock<HashMap<String, ModelCapabilities>>,
}

#[derive(Clone, Copy)]
struct RequestMode {
    streaming: bool,
    tools: bool,
    prompt_cache: bool,
}

impl RequestMode {
    fn from_capabilities(capabilities: &ModelCapabilities) -> Self {
        Self {
            streaming: capabilities.streaming,
            tools: capabilities.tools,
            prompt_cache: capabilities.prompt_cache,
        }
    }
}

fn user_message(text: String) -> Message {
    Message {
        role: Role::User,
        parts: vec![Part::Text(text)],
        interrupted: false,
    }
}

fn self_check_item(kind: SelfCheckKind, passed: bool) -> SelfCheckItem {
    let name = match kind {
        SelfCheckKind::Tools => "tools",
        SelfCheckKind::Streaming => "streaming",
        SelfCheckKind::LongContext => "long_context",
        SelfCheckKind::PromptCache => "prompt_cache",
    };
    let outcome = if passed { "passed" } else { "failed" };
    SelfCheckItem {
        kind,
        passed,
        detail_key: format!("providers.self_check.{name}.{outcome}"),
    }
}

fn cache_prefix() -> String {
    let mut prefix = String::new();
    for index in 0..CACHE_PREFIX_LINE_COUNT {
        prefix.push_str(&format!(
            "Thalion prompt cache prefix block {index}: stable content for cache detection.\n"
        ));
    }
    prefix
}

fn long_context_filler() -> String {
    const UNIT: &str = "The quick brown fox jumps over the lazy dog while the calm river flows past the old stone bridge. ";
    let mut filler = String::with_capacity(UNIT.len() * LONG_CONTEXT_REPEATS);
    for _ in 0..LONG_CONTEXT_REPEATS {
        filler.push_str(UNIT);
    }
    filler
}

fn builtin_capabilities(model: &str) -> Option<ModelCapabilities> {
    let model = model.to_ascii_lowercase();
    if model.starts_with("gpt-4o") {
        return Some(ModelCapabilities {
            context_window: 128_000,
            max_output: 16_384,
            tools: true,
            streaming: true,
            thinking: false,
            image_input: true,
            pdf_input: false,
            prompt_cache: true,
            source: CapabilitySource::Builtin,
        });
    }
    if model.starts_with("gpt-4.1") {
        return Some(ModelCapabilities {
            context_window: 1_047_576,
            max_output: 32_768,
            tools: true,
            streaming: true,
            thinking: false,
            image_input: true,
            pdf_input: false,
            prompt_cache: true,
            source: CapabilitySource::Builtin,
        });
    }
    None
}

fn conservative_default() -> ModelCapabilities {
    ModelCapabilities {
        context_window: 128_000,
        max_output: 4_096,
        tools: false,
        streaming: true,
        thinking: false,
        image_input: false,
        pdf_input: false,
        prompt_cache: false,
        source: CapabilitySource::Default,
    }
}

fn parse_models(models: WireModels) -> Vec<ModelInfo> {
    let mut parsed: Vec<ModelInfo> = models
        .data
        .into_iter()
        .filter(|model| is_chat_model(&model.id))
        .map(|model| ModelInfo {
            id: model.id,
            context_window: model.context_window,
        })
        .collect();
    parsed.sort_by(|left, right| {
        model_rank(&left.id)
            .cmp(&model_rank(&right.id))
            .then_with(|| left.id.cmp(&right.id))
    });
    parsed.dedup_by(|left, right| left.id == right.id);
    parsed.truncate(8);
    parsed
}

fn model_rank(id: &str) -> (u8, String) {
    let lower = id.to_ascii_lowercase();
    let rank = if lower.starts_with("gpt-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.starts_with("chatgpt")
    {
        0
    } else if lower.starts_with("claude-")
        || lower.starts_with("gemini-")
        || lower.starts_with("deepseek-")
        || lower.starts_with("qwen")
        || lower.starts_with("llama")
        || lower.starts_with("mistral")
        || lower.starts_with("command")
    {
        1
    } else {
        2
    };
    (rank, lower)
}

fn is_chat_model(id: &str) -> bool {
    const NON_CHAT_MARKERS: &[&str] = &[
        "embedding",
        "whisper",
        "tts",
        "dall-e",
        "moderation",
        "audio",
        "realtime",
        "transcribe",
        "rerank",
        "image",
        "video",
        "speech",
    ];
    let lower = id.to_ascii_lowercase();
    !NON_CHAT_MARKERS.iter().any(|marker| lower.contains(marker))
}

fn normalize_base_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.host_str()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    if url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    Some(url)
}

fn normalized_timeout(timeout: Duration) -> Duration {
    if timeout.is_zero() {
        DEFAULT_TIMEOUT
    } else {
        timeout
    }
}

fn endpoint_url(base: &Url, suffix: &str) -> Url {
    let mut url = base.clone();
    let path = url.path().trim_end_matches('/');
    let path = if path.is_empty() {
        format!("/v1/{suffix}")
    } else if path.ends_with("/v1") {
        format!("{path}/{suffix}")
    } else {
        format!("{path}/v1/{suffix}")
    };
    url.set_path(&path);
    url
}

fn classify_reqwest_error(error: reqwest::Error) -> ProviderError {
    if error.is_timeout() && error.is_connect() {
        retryable(ProviderError::Timeout, None)
    } else if error.is_timeout() {
        ProviderError::Timeout
    } else if error.is_connect() || error.is_redirect() || error.is_builder() {
        ProviderError::BadUrl
    } else {
        ProviderError::Network("the connection failed".to_owned())
    }
}

fn classify_sse_error(error: EventStreamError<ProviderError>) -> ProviderError {
    match error {
        EventStreamError::Transport(error) => error,
        EventStreamError::Utf8(_) => {
            ProviderError::Network("the completion stream was not valid UTF-8".to_owned())
        }
        EventStreamError::Parser(_) => {
            ProviderError::Network("the completion stream was not valid SSE".to_owned())
        }
    }
}

fn retryable(source: ProviderError, retry_after: Option<Duration>) -> ProviderError {
    ProviderError::Retryable {
        source: Box::new(source),
        retry_after,
    }
}

fn retry_after(value: &str, received: OffsetDateTime) -> Option<Duration> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(Duration::from_secs(value.parse().unwrap_or(u64::MAX)));
    }
    let formats = [
        format_description!(
            "[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] GMT"
        ),
        format_description!(
            "[weekday repr:short] [month repr:short] [day padding:space] [hour]:[minute]:[second] [year]"
        ),
    ];
    let date = formats
        .iter()
        .find_map(|format| PrimitiveDateTime::parse(value, format).ok())
        .or_else(|| obsolete_http_date(value, received))?;
    Some(
        (date.assume_utc() - received)
            .try_into()
            .unwrap_or_default(),
    )
}

fn obsolete_http_date(value: &str, received: OffsetDateTime) -> Option<PrimitiveDateTime> {
    let (_, tail) = value.split_once(", ")?;
    let (day_month, year_and_time) = tail.rsplit_once('-')?;
    let (year, clock) = year_and_time.split_once(' ')?;
    if year.len() != 2 || !year.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut full = received.year().div_euclid(100) * 100 + year.parse::<i32>().ok()?;
    if full <= received.year() - 50 {
        full += 100;
    }
    let (weekday, _) = value.split_once(',')?;
    let parse = |year| {
        PrimitiveDateTime::parse(
            &format!("{weekday}, {day_month}-{year:04} {clock}"),
            format_description!(
                "[weekday repr:long], [day]-[month repr:short]-[year] [hour]:[minute]:[second] GMT"
            ),
        )
        .ok()
    };
    let cutoff_year = received.year() + 50;
    if full > cutoff_year {
        return parse(full - 100);
    }
    let date = parse(full)?;
    if full == cutoff_year
        && (date.month(), date.day(), date.time())
            > (received.month(), received.day(), received.time())
    {
        return parse(full - 100);
    }
    Some(date)
}

struct ErrorResponse {
    detail: String,
    classification: String,
    truncated: bool,
}

impl ErrorResponse {
    fn parse(bytes: &[u8], api_key: &str, truncated: bool) -> Self {
        let text = String::from_utf8_lossy(bytes);
        let value = serde_json::from_slice::<Value>(bytes).ok();
        let error = value.as_ref().and_then(|v| v.get("error"));
        let field = |key: &str| {
            error
                .and_then(|v| v.get(key))
                .and_then(Value::as_str)
                .unwrap_or_default()
        };
        let detail = sanitize_detail(&text, api_key);
        let structured_classification = [field("code"), field("type"), field("message")].join(" ");
        let classification =
            sanitize_sensitive_text(&format!("{structured_classification} {text}"), api_key)
                .to_ascii_lowercase();
        Self {
            detail,
            classification,
            truncated,
        }
    }
}

fn map_http_error(status: u16, body: &ErrorResponse) -> ProviderError {
    let lower = body.classification.to_ascii_lowercase();
    match status {
        401 | 403 => ProviderError::InvalidKey,
        402 => ProviderError::InsufficientBalance,
        404 => ProviderError::BadUrl,
        408 | 504 | 524 => ProviderError::Timeout,
        429 if looks_insufficient(&lower) => ProviderError::InsufficientBalance,
        // A partial body cannot prove that an apparently ordinary 429 is not a
        // quota error whose marker appears after the inspection limit. Stop safely.
        429 if body.truncated => ProviderError::Http(status, body.detail.clone()),
        429 => ProviderError::RateLimited,
        _ if looks_invalid_key(&lower) => ProviderError::InvalidKey,
        _ if looks_insufficient(&lower) => ProviderError::InsufficientBalance,
        _ if looks_timeout(&lower) => ProviderError::Timeout,
        _ => ProviderError::Http(status, body.detail.clone()),
    }
}

fn looks_invalid_key(text: &str) -> bool {
    [
        "invalid api key",
        "invalid_api_key",
        "incorrect api key",
        "authentication",
        "unauthorized",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

fn looks_insufficient(text: &str) -> bool {
    [
        "quota",
        "insufficient",
        "balance",
        "credit",
        "billing",
        "payment required",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

fn looks_timeout(text: &str) -> bool {
    ["timed out", "timeout", "deadline exceeded"]
        .iter()
        .any(|needle| text.contains(needle))
}

fn sanitize_detail(body: &str, api_key: &str) -> String {
    sanitize_sensitive_text(body, api_key)
        .chars()
        .take(MAX_ERROR_DETAIL_CHARS)
        .collect()
}

fn sanitize_sensitive_text(body: &str, api_key: &str) -> String {
    let mut text = body.to_owned();
    if !api_key.is_empty() {
        text = text.replace(api_key, "[redacted]");
    }
    let text = text
        .split_whitespace()
        .map(|token| {
            let trimmed = token.trim_matches(|character: char| {
                !character.is_ascii_alphanumeric() && character != '-' && character != '_'
            });
            if trimmed.starts_with("sk-") && trimmed.len() > 8 {
                "[redacted]"
            } else {
                token
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    text
}

fn map_finish_reason(reason: Option<String>) -> StopReason {
    match reason.as_deref() {
        None | Some("stop") => StopReason::EndTurn,
        Some("tool_calls") | Some("function_call") => StopReason::ToolUse,
        Some("length") => StopReason::MaxTokens,
        Some("content_filter") => StopReason::ContentFilter,
        Some(other) => StopReason::Other(other.to_owned()),
    }
}

fn generated_tool_call_id() -> String {
    format!(
        "call_{}",
        GENERATED_TOOL_CALL.fetch_add(1, Ordering::Relaxed)
    )
}

fn text_parts(parts: &[Part]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Serialize)]
struct WireRequest {
    model: String,
    messages: Vec<WireMessage>,
    stream: bool,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<WireTool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_cache_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<WireStreamOptions>,
}

#[derive(Serialize)]
struct WireStreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct WireMessage {
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<WireToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

#[derive(Serialize)]
struct WireTool {
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireToolDefinition,
}

#[derive(Serialize)]
struct WireToolDefinition {
    name: String,
    description: String,
    parameters: Value,
}

#[derive(Serialize)]
struct WireToolCall {
    id: String,
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireToolCallFunction,
}

#[derive(Serialize)]
struct WireToolCallFunction {
    name: String,
    arguments: String,
}

fn build_request(request: ChatRequest, mode: RequestMode) -> WireRequest {
    let tools = if request.tools.is_empty() || !mode.tools {
        None
    } else {
        let mut tools = request.tools;
        tools.sort_by(|left, right| left.name.cmp(&right.name));
        Some(
            tools
                .into_iter()
                .map(|tool| WireTool {
                    kind: "function",
                    function: WireToolDefinition {
                        name: tool.name,
                        description: tool.description,
                        parameters: tool.schema,
                    },
                })
                .collect(),
        )
    };
    let tool_choice = tools.as_ref().map(|_| "auto");
    let mut messages = Vec::with_capacity(request.messages.len() + 1);
    messages.push(WireMessage {
        role: "system",
        content: Some(request.system),
        tool_calls: None,
        tool_call_id: None,
    });
    messages.extend(wire_messages(&request.messages));
    WireRequest {
        model: request.model,
        messages,
        stream: mode.streaming,
        max_tokens: request.max_output,
        tools,
        tool_choice,
        prompt_cache_key: if mode.prompt_cache {
            request.cache_key
        } else {
            None
        },
        stream_options: mode.streaming.then_some(WireStreamOptions {
            include_usage: true,
        }),
    }
}

fn wire_messages(messages: &[Message]) -> Vec<WireMessage> {
    let mut wire = Vec::new();
    for message in messages {
        match message.role {
            Role::User => {
                wire.push(WireMessage {
                    role: "user",
                    content: Some(text_parts(&message.parts)),
                    tool_calls: None,
                    tool_call_id: None,
                });
            }
            Role::Assistant => {
                let content = text_parts(&message.parts);
                let tool_calls: Vec<WireToolCall> = message
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::ToolCall(call) => Some(wire_tool_call(call)),
                        _ => None,
                    })
                    .collect();
                wire.push(WireMessage {
                    role: "assistant",
                    content: if content.is_empty() && !tool_calls.is_empty() {
                        None
                    } else {
                        Some(content)
                    },
                    tool_calls: if tool_calls.is_empty() {
                        None
                    } else {
                        Some(tool_calls)
                    },
                    tool_call_id: None,
                });
            }
            Role::Tool => {
                for part in &message.parts {
                    if let Part::ToolResult {
                        tool_call_id,
                        content,
                        ..
                    } = part
                    {
                        wire.push(WireMessage {
                            role: "tool",
                            content: Some(content.clone()),
                            tool_calls: None,
                            tool_call_id: Some(tool_call_id.clone()),
                        });
                    }
                }
            }
        }
    }
    wire
}

fn wire_tool_call(call: &ToolCall) -> WireToolCall {
    let arguments = match serde_json::to_string(&call.args) {
        Ok(arguments) => arguments,
        Err(_) => "null".to_owned(),
    };
    WireToolCall {
        id: call.id.clone(),
        kind: "function",
        function: WireToolCallFunction {
            name: call.name.clone(),
            arguments,
        },
    }
}

#[derive(Deserialize)]
struct WireModels {
    #[serde(default)]
    data: Vec<WireModel>,
}

#[derive(Deserialize)]
struct WireModel {
    id: String,
    #[serde(default, alias = "context_length")]
    context_window: Option<u32>,
}

#[derive(Deserialize, Default)]
struct WireUsage {
    total_tokens: Option<u64>,
    prompt_tokens: Option<u64>,
    input_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    output_tokens: Option<u64>,
    prompt_tokens_details: Option<WirePromptDetails>,
    completion_tokens_details: Option<WireCompletionDetails>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
}

impl WireUsage {
    fn into_usage(self) -> Usage {
        self.into_usage_with_previous(None)
    }

    fn into_usage_with_previous(self, previous: Option<&Usage>) -> Usage {
        let prompt_details = self.prompt_tokens_details.unwrap_or_default();
        let completion_details = self.completion_tokens_details.unwrap_or_default();
        Usage {
            input: self
                .prompt_tokens
                .or(self.input_tokens)
                .or_else(|| previous.map(|usage| usage.input))
                .unwrap_or(0),
            cached_input: prompt_details
                .cached_tokens
                .or(self.cache_read_input_tokens)
                .or_else(|| previous.map(|usage| usage.cached_input))
                .unwrap_or(0),
            cache_write_input: prompt_details
                .cache_write_tokens
                .or(self.cache_creation_input_tokens)
                .or_else(|| previous.map(|usage| usage.cache_write_input))
                .unwrap_or(0),
            output: self
                .completion_tokens
                .or(self.output_tokens)
                .or_else(|| previous.map(|usage| usage.output))
                .unwrap_or(0),
            reasoning_output: completion_details
                .reasoning_tokens
                .or(self.reasoning_tokens)
                .or_else(|| previous.map(|usage| usage.reasoning_output))
                .unwrap_or(0),
            total: self
                .total_tokens
                .or_else(|| previous.and_then(|usage| usage.total)),
        }
    }
}

#[derive(Deserialize, Default)]
struct WirePromptDetails {
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
}

#[derive(Deserialize, Default)]
struct WireCompletionDetails {
    reasoning_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct WireChunk {
    #[serde(default)]
    choices: Vec<WireChoice>,
    #[serde(default)]
    usage: Option<WireUsage>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize, Default)]
struct WireChoice {
    #[serde(default)]
    delta: WireDelta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct WireDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<WireToolCallDelta>,
}

#[derive(Deserialize)]
struct WireToolCallDelta {
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<WireFunctionDelta>,
}

#[derive(Deserialize, Default)]
struct WireFunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct WireCompletion {
    #[serde(default)]
    choices: Vec<WireCompletionChoice>,
    #[serde(default)]
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct WireCompletionChoice {
    #[serde(default)]
    message: Option<WireResponseMessage>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct WireResponseMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<WireResponseToolCall>>,
}

#[derive(Deserialize)]
struct WireResponseToolCall {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<WireResponseFunction>,
}

#[derive(Deserialize)]
struct WireResponseFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

fn parse_response_tool_call(
    call: WireResponseToolCall,
    truncated: bool,
) -> Result<Option<ToolCall>, ProviderError> {
    let Some(function) = call.function else {
        return if truncated {
            Ok(None)
        } else {
            Err(ProviderError::Unsupported(
                "a tool call had no function body".to_owned(),
            ))
        };
    };
    let name = function.name.or_else(|| (!truncated).then(String::new));
    let Some(name) = name else {
        return Ok(None);
    };
    if name.is_empty() {
        return Err(ProviderError::Unsupported(
            "a tool call had no function name".to_owned(),
        ));
    }
    let arguments = function.arguments.unwrap_or_default();
    let Some(args) = parse_tool_arguments(&arguments, truncated) else {
        return Ok(None);
    };
    Ok(Some(ToolCall {
        id: call.id.unwrap_or_else(generated_tool_call_id),
        name,
        args,
    }))
}

fn parse_tool_arguments(arguments: &str, truncated: bool) -> Option<Value> {
    if arguments.trim().is_empty() {
        return (!truncated).then_some(Value::Null);
    }
    match serde_json::from_str(arguments) {
        Ok(value) => Some(value),
        // The registry rejects null against its required object schema. Keep
        // the provider's call ID so the model can receive the matching error.
        Err(_) if !truncated => Some(Value::Null),
        Err(_) => None,
    }
}

#[derive(Default)]
struct PartialToolCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

impl PartialToolCall {
    fn into_tool_call(self, truncated: bool) -> Result<Option<ToolCall>, ProviderError> {
        let Some(name) = self.name else {
            if truncated {
                return Ok(None);
            }
            return Err(ProviderError::Unsupported(
                "a tool call had no function name".to_owned(),
            ));
        };
        let Some(args) = parse_tool_arguments(&self.arguments, truncated) else {
            return Ok(None);
        };
        Ok(Some(ToolCall {
            id: self.id.unwrap_or_else(generated_tool_call_id),
            name,
            args,
        }))
    }
}

struct StreamState {
    sse: BoxStream<'static, Result<eventsource_stream::Event, EventStreamError<ProviderError>>>,
    api_key: String,
    tool_calls: BTreeMap<u32, PartialToolCall>,
    next_tool_index: u32,
    usage: Option<Usage>,
    stop: Option<StopReason>,
    tools_flushed: bool,
    emitted_tool_call: bool,
    done_queued: bool,
    ended: bool,
    queue: VecDeque<Result<StreamEvent, ProviderError>>,
}

impl StreamState {
    fn handle_event(&mut self, data: &str) -> Result<(), ProviderError> {
        let chunk: WireChunk = serde_json::from_str(data).map_err(|_| {
            ProviderError::Network("the completion stream was not valid JSON".to_owned())
        })?;
        if let Some(error) = chunk.error
            && !error.is_null()
        {
            return Err(map_http_error(
                200,
                &ErrorResponse::parse(data.as_bytes(), &self.api_key, false),
            ));
        }
        for choice in chunk.choices {
            if let Some(content) = choice.delta.content
                && !content.is_empty()
            {
                self.queue.push_back(Ok(StreamEvent::TextDelta(content)));
            }
            for delta in choice.delta.tool_calls {
                self.push_tool_delta(delta);
            }
            if let Some(reason) = choice.finish_reason {
                if self.stop.is_none() {
                    self.stop = Some(map_finish_reason(Some(reason)));
                }
                self.flush_tool_calls()?;
            }
        }
        if let Some(usage) = chunk.usage {
            let merged = usage.into_usage_with_previous(self.usage.as_ref());
            self.usage = Some(merged.clone());
            self.queue.push_back(Ok(StreamEvent::Usage(merged)));
        }
        Ok(())
    }

    fn push_tool_delta(&mut self, delta: WireToolCallDelta) {
        let index = delta.index.unwrap_or_else(|| {
            let index = self.next_tool_index;
            self.next_tool_index = self.next_tool_index.saturating_add(1);
            index
        });
        self.next_tool_index = self.next_tool_index.max(index.saturating_add(1));
        let entry = self.tool_calls.entry(index).or_default();
        if let Some(id) = delta.id {
            entry.id = Some(id);
        }
        if let Some(function) = delta.function {
            if let Some(name) = function.name {
                entry.name.get_or_insert_with(String::new).push_str(&name);
            }
            if let Some(arguments) = function.arguments {
                entry.arguments.push_str(&arguments);
            }
        }
    }

    fn flush_tool_calls(&mut self) -> Result<(), ProviderError> {
        if self.tools_flushed {
            return Ok(());
        }
        self.tools_flushed = true;
        let truncated = matches!(self.stop, Some(StopReason::MaxTokens));
        let calls = std::mem::take(&mut self.tool_calls);
        for (_, call) in calls {
            if let Some(call) = call.into_tool_call(truncated)? {
                self.queue.push_back(Ok(StreamEvent::ToolCall(call)));
                self.emitted_tool_call = true;
            }
        }
        Ok(())
    }

    fn finish(&mut self) {
        if self.ended {
            return;
        }
        if !self.tools_flushed
            && let Err(error) = self.flush_tool_calls()
        {
            self.queue.push_back(Err(error));
            self.ended = true;
            return;
        }
        if !self.done_queued {
            if self.stop.is_none() && self.emitted_tool_call {
                self.stop = Some(StopReason::ToolUse);
            }
            self.queue.push_back(Ok(StreamEvent::Done(
                self.stop.take().unwrap_or(StopReason::EndTurn),
            )));
            self.done_queued = true;
        }
        self.ended = true;
    }
}

#[cfg(test)]
mod tests;
