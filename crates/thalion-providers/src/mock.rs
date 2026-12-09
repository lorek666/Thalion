//! Scripted provider shared by tests and the local Eval runner.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use futures::stream::{self, BoxStream, StreamExt};
use thalion_core::provider::{
    CapabilitySource, ChatRequest, ModelCapabilities, ModelInfo, Provider, ProviderError,
    SelfCheckItem, SelfCheckKind, SelfCheckReport, StreamEvent,
};

/// One response to a request, in script order.
pub enum Reply {
    Error(ProviderError),
    Stream(Vec<Result<StreamEvent, ProviderError>>),
    PendingRequest,
    PendingStream(Vec<Result<StreamEvent, ProviderError>>),
}

/// Records each request and consumes a scripted response, without network I/O.
pub struct MockProvider {
    state: Mutex<(VecDeque<Reply>, Vec<ChatRequest>)>,
    price_step: Option<u32>,
}

impl MockProvider {
    /// Create a provider with one scripted reply per expected request.
    pub fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        Self {
            state: Mutex::new((replies.into_iter().collect(), Vec::new())),
            price_step: None,
        }
    }

    /// Inject a soft context threshold for a deterministic fixture.
    pub fn with_price_step(mut self, price_step: u32) -> Self {
        self.price_step = Some(price_step);
        self
    }

    /// Return a copy of the requests observed so far, in order.
    pub fn requests(&self) -> Vec<ChatRequest> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .clone()
    }
}

#[async_trait]
impl Provider for MockProvider {
    fn id(&self) -> &str {
        "mock"
    }

    fn capabilities(&self, _model: &str) -> ModelCapabilities {
        ModelCapabilities {
            context_window: 128_000,
            max_output: 4_000,
            tools: true,
            streaming: true,
            thinking: false,
            image_input: false,
            pdf_input: false,
            prompt_cache: false,
            price_step: self.price_step,
            source: CapabilitySource::Builtin,
        }
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(vec![ModelInfo {
            id: "mock".into(),
            context_window: Some(128_000),
        }])
    }

    async fn self_check(&self, _model: &str) -> SelfCheckReport {
        SelfCheckReport {
            items: [
                (SelfCheckKind::Tools, true),
                (SelfCheckKind::Streaming, true),
                (SelfCheckKind::LongContext, true),
                (SelfCheckKind::PromptCache, false),
            ]
            .into_iter()
            .map(|(kind, passed)| SelfCheckItem {
                kind,
                passed,
                detail_key: "provider.mock".into(),
            })
            .collect(),
        }
    }

    async fn stream(
        &self,
        request: ChatRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let reply = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.1.push(request);
            state.0.pop_front()
        };
        match reply {
            Some(Reply::Stream(items)) => Ok(Box::pin(stream::iter(items))),
            Some(Reply::PendingStream(items)) => {
                Ok(Box::pin(stream::iter(items).chain(stream::pending())))
            }
            Some(Reply::PendingRequest) => std::future::pending().await,
            Some(Reply::Error(error)) => Err(error),
            None => Err(ProviderError::Unsupported("mock script exhausted".into())),
        }
    }
}
