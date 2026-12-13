use std::{collections::BTreeMap, sync::Arc, time::Duration};

use reqwest::{Client, ClientBuilder, Url};
use rmcp::transport::{
    common::client_side_sse::NeverRetry,
    streamable_http_client::{StreamableHttpClientTransport, StreamableHttpClientTransportConfig},
};

use crate::{
    DirectoryBinding, DirectoryPool, calls::DEFAULT_CALL_TIMEOUT, connected::DirectoryConnection,
};

mod transport;
use transport::DirectoryHttpClient;

/// A credential-free HTTPS service endpoint and its locally authorized directory policy.
pub struct HttpDirectoryBinding {
    /// Host-defined service identity and tool labels.
    pub directory: DirectoryBinding,
    /// A fixed HTTPS endpoint approved by the host.
    pub endpoint: String,
}

impl DirectoryPool {
    /// Enroll explicitly approved, unauthenticated HTTPS services. Connection is lazy.
    pub fn https(bindings: impl IntoIterator<Item = HttpDirectoryBinding>) -> Option<Self> {
        let bindings: Option<Vec<_>> = bindings
            .into_iter()
            .map(|binding| Some((binding.directory, endpoint(&binding.endpoint)?)))
            .collect();
        create_pool(bindings?, true)
    }
}

fn endpoint(raw: &str) -> Option<Url> {
    let authority = raw.strip_prefix("https://")?.split('/').next()?;
    if authority.is_empty()
        || authority.contains('@')
        || raw.len() > 2048
        || raw.contains('\\')
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn safe_builder() -> ClientBuilder {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
}

fn create_pool(bindings: Vec<(DirectoryBinding, Url)>, https_only: bool) -> Option<DirectoryPool> {
    let mut endpoints = BTreeMap::new();
    let mut policies = Vec::new();
    for (policy, url) in bindings {
        if endpoints.insert(policy.local_id.clone(), url).is_some() {
            return None;
        }
        policies.push(policy);
    }
    DirectoryPool::with_connector(
        policies,
        Some(DEFAULT_CALL_TIMEOUT),
        move |binding, snapshot| {
            let url = endpoints.get(&binding.local_id).cloned();
            Box::pin(async move {
                let url = url?;
                let client = safe_builder().https_only(https_only).build().ok()?;
                let mut config = StreamableHttpClientTransportConfig::with_uri(url.as_str())
                    .max_concurrent_requests(1)
                    .reinit_on_expired_session(false);
                config.retry_config = Arc::new(NeverRetry::default());
                let adapter = DirectoryHttpClient::new(client, url, binding.frame_bytes);
                let transport = StreamableHttpClientTransport::with_client(adapter, config);
                DirectoryConnection::attach_transport(transport, binding, snapshot).await
            })
        },
    )
}

#[cfg(test)]
mod tests;
