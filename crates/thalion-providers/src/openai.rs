//! OpenAI-compatible provider.
//!
//! The default relay is an OpenAI-compatible endpoint. This module only
//! speaks that wire protocol; it does not contain vendor-specific branches.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use eventsource_stream::{EventStreamError, Eventsource};
use futures::stream::{self, BoxStream, StreamExt};
use reqwest::{Client, Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use thalion_core::provider::SelfCheckItem;
use thalion_core::provider::{
    CacheInputAccounting, ChatRequest, ModelCapabilities, ModelInfo, Provider, ProviderError,
    SelfCheckReport, StopReason, StreamEvent, ToolCall, Usage,
};
use thalion_core::session::{Message, Part, Role};
use thalion_core::store::{StoreError, thalion_home};
use time::macros::format_description;
use time::{OffsetDateTime, PrimitiveDateTime};

use crate::catalog::{Continuation, ModelCatalog, Page, collect_pages, read_page};
use crate::registry::{CapabilityStore, builtin_compatible, conservative_default};
use crate::selfcheck::{
    CACHE_PROBE_KEY, LONG_CONTEXT_PROBE_SYSTEM, STREAMING_PROBE_SYSTEM, TOOLS_PROBE_SYSTEM_PREFIX,
};

const PROVIDER_ID: &str = "openai-compatible";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;
const MAX_ERROR_DETAIL_CHARS: usize = 512;

static GENERATED_TOOL_CALL: AtomicU64 = AtomicU64::new(1);

/// How to reach one OpenAI-compatible relay.
///
/// The API key is deliberately absent: it is read from the OS keyring when
/// the provider is created and never stored in configuration.
#[derive(Clone)]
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

impl fmt::Debug for OpenAiCompatibleConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiCompatibleConfig")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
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
    #[error("the local capability files could not be opened")]
    CapabilityStorage,
    #[error("the HTTP client could not be created")]
    Client(#[source] reqwest::Error),
}

impl From<CredentialError> for ProviderInitError {
    fn from(error: CredentialError) -> Self {
        Self::Credential(error)
    }
}

#[derive(Clone)]
pub(crate) struct SecretKey(String);

impl SecretKey {
    #[cfg(any(
        target_os = "macos",
        test,
        feature = "manual-smoke",
        feature = "desktop-connections"
    ))]
    pub(crate) fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretKey([redacted])")
    }
}

pub(crate) trait KeySource {
    fn load(&self, service: &str, account: &str) -> Result<SecretKey, CredentialError>;
}

pub(crate) struct KeyringSource;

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
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl OpenAiCompatibleProvider {
    /// Read the key from the OS keyring and create the provider.
    pub fn connect(config: OpenAiCompatibleConfig) -> Result<Self, ProviderInitError> {
        Self::connect_in(config, &KeyringSource, &thalion_home())
    }

    pub(crate) fn connect_in(
        config: OpenAiCompatibleConfig,
        source: &dyn KeySource,
        home: &Path,
    ) -> Result<Self, ProviderInitError> {
        Self::connect_with_source(config, source)?
            .with_capability_home(home, OffsetDateTime::now_utc)
    }

    fn with_capability_home(
        mut self,
        home: &Path,
        now: impl Fn() -> OffsetDateTime + Send + Sync + 'static,
    ) -> Result<Self, ProviderInitError> {
        let endpoint = endpoint_url(&self.base_url, "chat/completions");
        self.capabilities = CapabilityStore::persisted(home, endpoint.as_str(), now)
            .map_err(|_| ProviderInitError::CapabilityStorage)?;
        Ok(self)
    }

    pub(crate) fn connect_with_source(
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
            capabilities: CapabilityStore::new(),
        })
    }

    /// The connection test: fetch `/v1/models` with the models timeout.
    pub async fn test_connection(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.list_models().await
    }

    /// Discover the full bounded list returned by the OpenAI-compatible models endpoint.
    pub async fn model_catalog(&self) -> Result<ModelCatalog, ProviderError> {
        collect_pages(self.timeout, 1, |_, timeout| self.model_page(timeout)).await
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
        let baseline = builtin_compatible(model).unwrap_or_else(conservative_default);
        self.capabilities.check(self, model, baseline, force).await
    }

    /// Check a connected model. The flag forces a new measurement. The
    /// returned boolean is false if a transient failure prevented caching.
    pub async fn check_connection_model(
        &self,
        model: &str,
        retest: bool,
    ) -> Result<(SelfCheckReport, bool), StoreError> {
        let (report, saved) = self.checked(model, retest).await;
        Ok((report, saved?))
    }

    #[cfg(test)]
    fn apply_self_check(&self, model: &str, items: &[SelfCheckItem]) {
        let baseline = builtin_compatible(model).unwrap_or_else(conservative_default);
        let capabilities = crate::selfcheck::apply_results(baseline, items);
        self.capabilities.record_self_check(model, capabilities);
    }

    /// A user override wins over self-check and built-in capabilities.
    pub fn set_user_override(
        &self,
        model: impl Into<String>,
        capabilities: ModelCapabilities,
    ) -> Result<(), StoreError> {
        self.capabilities.set_override(&model.into(), capabilities)
    }

    /// Forget the user override of `model`, so that the self-check result or
    /// the built-in entry answers for it again. Returns whether there was one.
    pub fn clear_user_override(&self, model: impl Into<String>) -> Result<bool, StoreError> {
        self.capabilities.clear_override(&model.into())
    }

    async fn model_page(&self, timeout: Duration) -> Result<Page, ProviderError> {
        let url = endpoint_url(&self.base_url, "models");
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
        parse_models(read_page(response).await?).checked(&self.api_key)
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
        let capabilities = self.capabilities.resolve_compatible(&request.model);
        let mut mode = RequestMode::for_request(&request, &capabilities);
        mode.streaming = streaming.unwrap_or(mode.streaming);
        self.open_stream_with_mode(request, mode).await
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
}

pub(crate) struct HttpRequest {
    pub(crate) method: Method,
    pub(crate) url: Url,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
    pub(crate) timeout: Option<Duration>,
}

impl HttpRequest {
    pub(crate) fn get(url: Url, authorization: String, timeout: Option<Duration>) -> Self {
        Self {
            method: Method::GET,
            url,
            headers: vec![("Authorization".to_owned(), authorization)],
            body: Vec::new(),
            timeout,
        }
    }

    pub(crate) fn post(url: Url, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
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
pub(crate) trait HttpTransport: Send + Sync {
    async fn send(&self, request: HttpRequest) -> Result<ProviderResponse, ProviderError>;
}

pub(crate) struct ReqwestTransport {
    client: Client,
}

impl ReqwestTransport {
    pub(crate) fn new(client: Client) -> Self {
        Self { client }
    }

    fn prepare(&self, request: HttpRequest) -> reqwest::RequestBuilder {
        let mut builder = self.client.request(request.method, request.url);
        if let Some(timeout) = request.timeout {
            builder = builder.timeout(timeout);
        }
        for (name, value) in request.headers {
            if (name.eq_ignore_ascii_case("authorization")
                || name.eq_ignore_ascii_case("x-api-key"))
                && let Ok(mut header) = value.parse::<reqwest::header::HeaderValue>()
            {
                header.set_sensitive(true);
                builder = builder.header(name, header);
                continue;
            }
            builder = builder.header(name, value);
        }
        builder.body(request.body)
    }
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn send(&self, request: HttpRequest) -> Result<ProviderResponse, ProviderError> {
        let response = self
            .prepare(request)
            .send()
            .await
            .map_err(classify_reqwest_error)?;
        Ok(ProviderResponse::Http(response))
    }
}

pub(crate) enum ProviderResponse {
    Http(reqwest::Response),
    #[cfg(test)]
    Mock(MockResponseData),
}

#[cfg(test)]
pub(crate) struct MockResponseData {
    status: u16,
    content_type: Option<String>,
    body: Vec<u8>,
    chunk_size: usize,
}

impl ProviderResponse {
    pub(crate) fn status(&self) -> u16 {
        match self {
            Self::Http(response) => response.status().as_u16(),
            #[cfg(test)]
            Self::Mock(response) => response.status,
        }
    }

    pub(crate) fn is_success(&self) -> bool {
        (200..300).contains(&self.status())
    }

    pub(crate) fn retry_after(&self) -> Option<&str> {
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

    pub(crate) fn content_type(&self) -> Option<&str> {
        match self {
            Self::Http(response) => response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok()),
            #[cfg(test)]
            Self::Mock(response) => response.content_type.as_deref(),
        }
    }

    pub(crate) async fn text(self) -> Result<String, ProviderError> {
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

    pub(crate) fn byte_stream(self) -> BoxStream<'static, Result<Vec<u8>, ProviderError>> {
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
    pub(crate) fn mock(status: u16, content_type: impl Into<String>, body: Vec<u8>) -> Self {
        Self::Mock(MockResponseData {
            status,
            content_type: Some(content_type.into()),
            body,
            chunk_size: 64,
        })
    }

    #[cfg(test)]
    pub(crate) fn mock_json(status: u16, body: Value) -> Self {
        Self::mock(status, "application/json", body.to_string().into_bytes())
    }

    #[cfg(test)]
    pub(crate) fn mock_sse(body: impl Into<String>) -> Self {
        Self::mock(200, "text/event-stream", body.into().into_bytes())
    }
}

#[async_trait]
impl Provider for OpenAiCompatibleProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn capabilities(&self, model: &str) -> ModelCapabilities {
        self.capabilities.resolve_compatible(model)
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(self.model_catalog().await?.search(""))
    }

    fn cache_input_accounting(&self) -> CacheInputAccounting {
        // The compatible adapter also accepts arbitrary relay usage dialects.
        // Only the directly verified official wire endpoint proves inclusion.
        let endpoint = endpoint_url(&self.base_url, "chat/completions");
        if endpoint.scheme() == "https"
            && endpoint.host_str() == Some("api.openai.com")
            && endpoint.port_or_known_default() == Some(443)
            && endpoint.path() == "/v1/chat/completions"
        {
            CacheInputAccounting::Inclusive
        } else {
            CacheInputAccounting::Unknown
        }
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

    fn for_request(request: &ChatRequest, capabilities: &ModelCapabilities) -> Self {
        if request.system.starts_with(TOOLS_PROBE_SYSTEM_PREFIX) {
            Self {
                streaming: false,
                tools: true,
                prompt_cache: false,
            }
        } else if request.system == STREAMING_PROBE_SYSTEM {
            Self {
                streaming: true,
                tools: false,
                prompt_cache: false,
            }
        } else if request.system == LONG_CONTEXT_PROBE_SYSTEM {
            Self {
                streaming: false,
                tools: false,
                prompt_cache: false,
            }
        } else if request.cache_key.as_deref() == Some(CACHE_PROBE_KEY) {
            Self {
                streaming: false,
                tools: false,
                prompt_cache: true,
            }
        } else {
            Self::from_capabilities(capabilities)
        }
    }
}

fn parse_models(models: WireModels) -> Page {
    let parsed = models
        .data
        .into_iter()
        .filter(|model| is_chat_model(&model.id))
        .map(|model| ModelInfo {
            id: model.id,
            context_window: model.context_window,
        })
        .collect();
    Page {
        models: parsed,
        next: if models.has_more {
            Continuation::Unavailable
        } else {
            Continuation::End
        },
    }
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

/// Validate and normalize the actual completion endpoint before initializing a client.
/// Callers can match application state to this credential-free endpoint locally.
pub fn relay_completion_endpoint(raw: &str) -> Result<String, ProviderInitError> {
    let base = normalize_base_url(raw).ok_or(ProviderInitError::BadUrl)?;
    Ok(endpoint_url(&base, "chat/completions").into())
}

pub(crate) fn normalize_base_url(raw: &str) -> Option<Url> {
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

pub(crate) fn normalized_timeout(timeout: Duration) -> Duration {
    if timeout.is_zero() {
        DEFAULT_TIMEOUT
    } else {
        timeout
    }
}

pub(crate) fn endpoint_url(base: &Url, suffix: &str) -> Url {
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

pub(crate) fn classify_reqwest_error(error: reqwest::Error) -> ProviderError {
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

pub(crate) fn retryable(source: ProviderError, retry_after: Option<Duration>) -> ProviderError {
    ProviderError::Retryable {
        source: Box::new(source),
        retry_after,
    }
}

pub(crate) fn retry_after(value: &str, received: OffsetDateTime) -> Option<Duration> {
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

pub(crate) struct ErrorResponse {
    pub(crate) detail: String,
    pub(crate) classification: String,
    pub(crate) truncated: bool,
}

impl ErrorResponse {
    pub(crate) fn parse(bytes: &[u8], api_key: &str, truncated: bool) -> Self {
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

pub(crate) fn map_http_error(status: u16, body: &ErrorResponse) -> ProviderError {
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
        _ if looks_context_overflow(&lower) => ProviderError::ContextOverflow,
        _ if looks_invalid_key(&lower) => ProviderError::InvalidKey,
        _ if looks_insufficient(&lower) => ProviderError::InsufficientBalance,
        _ if looks_timeout(&lower) => ProviderError::Timeout,
        _ => ProviderError::Http(status, body.detail.clone()),
    }
}

pub(crate) fn looks_context_overflow(text: &str) -> bool {
    [
        "context_length_exceeded",
        "maximum context length",
        "context window exceeded",
        "prompt is too long",
        "input token count exceeds",
        "maximum number of tokens allowed",
        "reduce the length of the messages",
    ]
    .iter()
    .any(|needle| text.contains(needle))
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

pub(crate) fn looks_insufficient(text: &str) -> bool {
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
    text.split_whitespace()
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
        .join(" ")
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
    if !request.system.is_empty() {
        messages.push(WireMessage {
            role: "system",
            content: Some(request.system),
            tool_calls: None,
            tool_call_id: None,
        });
    }
    messages.extend(wire_messages(&request.messages));
    if !request.dynamic_environment.is_empty() {
        if let Some(last) = messages.last_mut().filter(|last| last.role == "user") {
            let text = last.content.get_or_insert_with(String::new);
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&request.dynamic_environment);
        } else {
            messages.push(WireMessage {
                role: "user",
                content: Some(request.dynamic_environment),
                tool_calls: None,
                tool_call_id: None,
            });
        }
    }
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
    data: Vec<WireModel>,
    #[serde(default)]
    has_more: bool,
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
                .or_else(|| previous.and_then(|usage| usage.input)),
            cached_input: prompt_details
                .cached_tokens
                .or(self.cache_read_input_tokens)
                .or_else(|| previous.and_then(|usage| usage.cached_input)),
            cache_write_input: prompt_details
                .cache_write_tokens
                .or(self.cache_creation_input_tokens)
                .or_else(|| previous.and_then(|usage| usage.cache_write_input)),
            output: self
                .completion_tokens
                .or(self.output_tokens)
                .or_else(|| previous.and_then(|usage| usage.output)),
            reasoning_output: completion_details
                .reasoning_tokens
                .or(self.reasoning_tokens)
                .or_else(|| previous.and_then(|usage| usage.reasoning_output)),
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
        provider_state: None,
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
            provider_state: None,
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
        let indexless = delta.index.is_none();
        let index = match delta.index {
            Some(index) => index,
            None => self.indexless_tool_index(&delta),
        };
        self.next_tool_index = self.next_tool_index.max(index.saturating_add(1));
        let entry = self.tool_calls.entry(index).or_default();
        if let Some(id) = delta.id {
            entry.id.get_or_insert(id);
        }
        if let Some(function) = delta.function {
            if let Some(name) = function.name {
                merge_tool_name(&mut entry.name, name, indexless);
            }
            if let Some(arguments) = function.arguments {
                let duplicate_json_arguments =
                    indexless && same_complete_arguments(&entry.arguments, &arguments);
                if !duplicate_json_arguments {
                    entry.arguments.push_str(&arguments);
                }
            }
        }
    }

    fn indexless_tool_index(&mut self, delta: &WireToolCallDelta) -> u32 {
        let arguments = delta
            .function
            .as_ref()
            .and_then(|function| function.arguments.as_deref());

        if let Some(id) = delta.id.as_deref() {
            if let Some((index, _)) = self
                .tool_calls
                .iter()
                .find(|(_, call)| call.id.as_deref() == Some(id))
            {
                return *index;
            }

            if let Some((&index, call)) = self.tool_calls.last_key_value()
                && call.id.is_none()
                && !starts_new_indexless_call(call, arguments)
            {
                return index;
            }

            return self.next_tool_index;
        }

        if let Some((&index, call)) = self.tool_calls.last_key_value()
            && !starts_new_indexless_call(call, arguments)
        {
            return index;
        }

        self.next_tool_index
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

fn starts_new_indexless_call(previous: &PartialToolCall, incoming_arguments: Option<&str>) -> bool {
    // Without an index or ID, name-only pieces stay with the latest call. Once
    // the previous arguments form JSON, a different arguments payload starts
    // a new call, including when it reuses the same name.
    let Some(incoming_arguments) = incoming_arguments else {
        return false;
    };
    let Some(previous_arguments) = complete_arguments(&previous.arguments) else {
        return false;
    };
    !complete_arguments(incoming_arguments).is_some_and(|incoming| incoming == previous_arguments)
}

fn complete_arguments(arguments: &str) -> Option<Value> {
    serde_json::from_str(arguments).ok()
}

fn same_complete_arguments(existing: &str, incoming: &str) -> bool {
    complete_arguments(existing)
        .zip(complete_arguments(incoming))
        .is_some_and(|(existing, incoming)| existing == incoming)
}

fn merge_tool_name(name: &mut Option<String>, fragment: String, deduplicate_repeated: bool) {
    let Some(existing) = name else {
        *name = Some(fragment);
        return;
    };
    if fragment.len() > existing.len() && fragment.starts_with(existing.as_str()) {
        *existing = fragment;
        return;
    }
    if deduplicate_repeated && existing == &fragment {
        return;
    }
    existing.push_str(&fragment);
}

#[cfg(test)]
mod tests;
