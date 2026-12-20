use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, stream::BoxStream};
use thalion_core::provider::{
    CacheInputAccounting, ChatRequest, ModelCapabilities, ModelInfo, Provider, ProviderError,
    ProviderErrorKind, SelfCheckReport, StopReason, StreamEvent,
};
use thalion_core::session::{Message, Part, Role};

use super::{BoundKey, ConnectionError, ConnectionProfile, NativeVault, Protocol, SERVICE, Vault};
use crate::anthropic::{AnthropicConfig, AnthropicProvider};
use crate::catalog::ModelCatalog;
use crate::gemini::{GeminiConfig, GeminiProvider, validate_model_id};
use crate::openai::{
    CredentialError, OpenAiCompatibleConfig, OpenAiCompatibleProvider, ProviderInitError,
};

enum Adapter {
    Compatible(OpenAiCompatibleProvider),
    Anthropic(AnthropicProvider),
    Gemini(GeminiProvider),
}

impl Adapter {
    fn as_provider(&self) -> &dyn Provider {
        match self {
            Self::Compatible(provider) => provider,
            Self::Anthropic(provider) => provider,
            Self::Gemini(provider) => provider,
        }
    }
}

#[async_trait]
impl Provider for Adapter {
    fn id(&self) -> &str {
        self.as_provider().id()
    }

    fn capabilities(&self, model: &str) -> ModelCapabilities {
        self.as_provider().capabilities(model)
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.as_provider().list_models().await
    }

    fn cache_input_accounting(&self) -> CacheInputAccounting {
        self.as_provider().cache_input_accounting()
    }

    async fn self_check(&self, model: &str) -> SelfCheckReport {
        self.as_provider().self_check(model).await
    }

    async fn stream(
        &self,
        request: ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        self.as_provider().stream(request).await
    }
}

/// A prepared adapter. Call verification before offering to make it the active connection.
pub struct PendingConnection {
    adapter: Adapter,
    key: BoundKey,
}

/// Successful discovery, not yet committed. Dropping a superseded attempt never writes its key.
pub struct VerifiedConnection {
    active: ActiveConnection,
    key: BoundKey,
}

/// An authenticated connection and its local searchable catalog.
pub struct ActiveConnection {
    adapter: Arc<Adapter>,
    catalog: ModelCatalog,
}

impl ConnectionProfile {
    /// Prepare on a blocking worker. A missing input reopens only this profile's native keyring slot.
    pub fn prepare(
        self,
        app_home: &Path,
        input: Option<String>,
    ) -> Result<PendingConnection, ConnectionError> {
        self.prepare_with(app_home, input, &NativeVault)
    }

    pub(super) fn prepare_with(
        self,
        home: &Path,
        input: Option<String>,
        vault: &impl Vault,
    ) -> Result<PendingConnection, ConnectionError> {
        if !home.is_absolute() {
            return Err(ConnectionError::Storage);
        }
        let key = BoundKey::resolve(&self, input, vault)?;
        let base = self.base.as_str();
        let adapter = match self.definition.protocol {
            Protocol::OpenaiCompatible => OpenAiCompatibleProvider::connect_in(
                OpenAiCompatibleConfig::new(base, SERVICE, &self.slot),
                &key,
                home,
            )
            .map(Adapter::Compatible),
            Protocol::Anthropic => AnthropicProvider::connect_in(
                AnthropicConfig::with_base_url(base, SERVICE, &self.slot),
                &key,
                home,
            )
            .map(Adapter::Anthropic),
            Protocol::Gemini => GeminiProvider::connect_in(
                GeminiConfig::with_base_url(base, SERVICE, &self.slot),
                &key,
                home,
            )
            .map(Adapter::Gemini),
        }
        .map_err(|error| match error {
            ProviderInitError::BadUrl => ConnectionError::Request(ProviderErrorKind::BadUrl),
            ProviderInitError::Credential(CredentialError::MissingKey) => {
                ConnectionError::MissingKey
            }
            ProviderInitError::Credential(_) => ConnectionError::Keyring,
            ProviderInitError::EmptyKey => ConnectionError::InvalidKey,
            ProviderInitError::CapabilityStorage => ConnectionError::Storage,
            ProviderInitError::Client(_) => ConnectionError::Request(ProviderErrorKind::Network),
        })?;
        Ok(PendingConnection { adapter, key })
    }
}

impl PendingConnection {
    /// Test the connection and discover models in one operation, without writing the supplied key.
    pub async fn verify(self) -> Result<VerifiedConnection, ConnectionError> {
        let catalog = match &self.adapter {
            Adapter::Compatible(adapter) => adapter.model_catalog().await,
            Adapter::Anthropic(adapter) => adapter.model_catalog().await,
            Adapter::Gemini(adapter) => adapter.model_catalog().await,
        }
        .map_err(|error| ConnectionError::Request(error.category()))?;
        Ok(VerifiedConnection {
            active: ActiveConnection {
                adapter: Arc::new(self.adapter),
                catalog,
            },
            key: self.key,
        })
    }
}

impl VerifiedConnection {
    pub(super) fn connection(&self) -> &ActiveConnection {
        &self.active
    }
    pub(super) fn bound_key(&self) -> &BoundKey {
        &self.key
    }

    /// Activate on a blocking worker, only after checking the user still wants this attempt.
    pub fn activate(self) -> Result<ActiveConnection, ConnectionError> {
        self.activate_with(&NativeVault)
    }

    pub(super) fn activate_with(
        self,
        vault: &impl Vault,
    ) -> Result<ActiveConnection, ConnectionError> {
        self.key.save_if_new(vault)?;
        Ok(self.active)
    }
}

impl ActiveConnection {
    /// Search the snapshot without another authenticated request.
    pub fn catalog(&self) -> &ModelCatalog {
        &self.catalog
    }

    /// The native adapter for the agent loop. No raw credential is exposed.
    pub fn provider(&self) -> &dyn Provider {
        self.adapter.as_provider()
    }

    /// Clone a provider handle that keeps the verified adapter and HTTP client alive.
    pub fn shared_provider(&self) -> Arc<dyn Provider> {
        Arc::clone(&self.adapter) as Arc<dyn Provider>
    }

    /// Check a discovered or manually entered model; transient failures cannot unlock onboarding.
    pub async fn check_model(
        &self,
        model: &str,
        retest: bool,
    ) -> Result<SelfCheckReport, ConnectionError> {
        if model.is_empty()
            || model.len() > 512
            || model.trim() != model
            || model.chars().any(char::is_control)
        {
            return Err(ConnectionError::Model);
        }
        if matches!(self.adapter.as_ref(), Adapter::Gemini(_)) {
            validate_model_id(model).map_err(|_| ConnectionError::Model)?;
        }
        let requires_stream = self.confirm_chat(model).await?;
        let (report, settled) = match self.adapter.as_ref() {
            Adapter::Compatible(adapter) => adapter.check_connection_model(model, retest).await,
            Adapter::Anthropic(adapter) => adapter.check_connection_model(model, retest).await,
            Adapter::Gemini(adapter) => adapter.check_connection_model(model, retest).await,
        }
        .map_err(|_| ConnectionError::Storage)?;
        if settled && (!requires_stream || self.provider().capabilities(model).streaming) {
            Ok(report)
        } else {
            Err(ConnectionError::Inconclusive)
        }
    }

    async fn confirm_chat(&self, model: &str) -> Result<bool, ConnectionError> {
        let request = ChatRequest {
            model: model.to_owned(),
            system: String::new(),
            messages: vec![Message {
                role: Role::User,
                parts: vec![Part::Text("Reply with OK.".into())],
                interrupted: false,
            }],
            tools: Vec::new(),
            max_output: 32,
            dynamic_environment: String::new(),
            cache_key: None,
        };
        let open = |streaming| {
            let request = request.clone();
            async move {
                match self.adapter.as_ref() {
                    Adapter::Compatible(adapter) => {
                        adapter.open_stream(request, Some(streaming)).await
                    }
                    Adapter::Anthropic(adapter) => {
                        adapter.open_stream(request, Some(streaming)).await
                    }
                    Adapter::Gemini(adapter) => adapter.open_stream(request, Some(streaming)).await,
                }
            }
        };
        let (mut events, requires_stream) = match open(false).await {
            Ok(events) => (events, false),
            Err(ProviderError::Http(400 | 422 | 501, _)) => (
                open(true)
                    .await
                    .map_err(|error| ConnectionError::Request(error.category()))?,
                true,
            ),
            Err(error) => return Err(ConnectionError::Request(error.category())),
        };
        let mut text = false;
        let mut finished = false;
        while let Some(event) = events.next().await {
            match event.map_err(|error| ConnectionError::Request(error.category()))? {
                StreamEvent::TextDelta(delta) if !finished => text |= !delta.trim().is_empty(),
                StreamEvent::Done(StopReason::EndTurn) if !finished => finished = true,
                StreamEvent::Usage(_) => {}
                _ => return Err(ConnectionError::Inconclusive),
            }
        }
        (text && finished)
            .then_some(requires_stream)
            .ok_or(ConnectionError::Inconclusive)
    }
}
