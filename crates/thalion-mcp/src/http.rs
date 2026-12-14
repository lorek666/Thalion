use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use reqwest::{Client, ClientBuilder, Url};
use rmcp::transport::{
    common::client_side_sse::NeverRetry,
    streamable_http_client::{StreamableHttpClientTransport, StreamableHttpClientTransportConfig},
};

use crate::{
    DirectoryBinding, DirectoryPool, McpCredentialStore, calls::DEFAULT_CALL_TIMEOUT,
    connected::DirectoryConnection, pool::AuthenticatedHttpPool,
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

/// A fixed HTTPS MCP service bound to one account and its private cache partition.
#[derive(Clone)]
pub struct AuthenticatedHttpBinding {
    /// Host-defined service identity and tool labels.
    pub directory: DirectoryBinding,
    /// A fixed HTTPS endpoint approved by the host.
    pub endpoint: String,
    /// Opaque keyring account identity; it is never written to SQLite.
    pub account: String,
    /// Host-provided safe partition key or stable account digest.
    pub account_partition: String,
    /// OS keyring or in-memory test credential store.
    pub credentials: Arc<dyn McpCredentialStore>,
    /// Absolute profile directory for the isolated private cache, when enabled.
    pub private_cache_home: Option<PathBuf>,
}

impl DirectoryPool {
    /// Enroll explicitly approved, unauthenticated HTTPS services. Connection is lazy.
    pub fn https(bindings: impl IntoIterator<Item = HttpDirectoryBinding>) -> Option<Self> {
        let bindings: Option<Vec<_>> = bindings
            .into_iter()
            .map(|binding| Some((binding.directory, endpoint(&binding.endpoint)?)))
            .collect();
        create_pool(bindings?, true, None)
    }

    /// Create a lazy HTTPS connection that requires the bound account's keyring token.
    pub fn authenticated_https(binding: AuthenticatedHttpBinding) -> Option<AuthenticatedHttpPool> {
        AuthenticatedHttpPool::new(binding)
    }
}

pub(crate) fn endpoint(raw: &str) -> Option<Url> {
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

pub(crate) fn create_pool(
    bindings: Vec<(DirectoryBinding, Url)>,
    https_only: bool,
    credential: Option<(Arc<dyn McpCredentialStore>, String)>,
) -> Option<DirectoryPool> {
    create_pool_with_root(bindings, https_only, credential, None)
}

pub(crate) fn create_pool_with_root(
    bindings: Vec<(DirectoryBinding, Url)>,
    https_only: bool,
    credential: Option<(Arc<dyn McpCredentialStore>, String)>,
    root_certificate: Option<Vec<u8>>,
) -> Option<DirectoryPool> {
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
            let credential = credential.clone();
            let root_certificate = root_certificate.clone();
            Box::pin(async move {
                let url = url?;
                let token = match credential {
                    Some((store, account)) => {
                        let service = binding.local_id.clone();
                        Some(
                            tokio::task::spawn_blocking(move || {
                                store.load(&service, &account).ok()
                            })
                            .await
                            .ok()??,
                        )
                    }
                    None => None,
                };
                let mut builder = safe_builder().https_only(https_only);
                if let Some(root) = root_certificate {
                    builder =
                        builder.add_root_certificate(reqwest::Certificate::from_pem(&root).ok()?);
                }
                let client = builder.build().ok()?;
                let mut config = StreamableHttpClientTransportConfig::with_uri(url.as_str())
                    .max_concurrent_requests(1)
                    .reinit_on_expired_session(false);
                config.retry_config = Arc::new(NeverRetry::default());
                let adapter = DirectoryHttpClient::new(
                    client,
                    url,
                    binding.frame_bytes,
                    token,
                    snapshot.clone(),
                );
                let transport = StreamableHttpClientTransport::with_client(adapter, config);
                DirectoryConnection::attach_transport(transport, binding, snapshot).await
            })
        },
    )
}

#[cfg(test)]
mod tests;
