use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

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

type DnsAttempt = Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, ()>> + Send>>;
pub(crate) type DnsResolver = Arc<dyn Fn(String, u16) -> DnsAttempt + Send + Sync>;
static DNS_LOOKUPS_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
const MAX_DNS_LOOKUPS_IN_FLIGHT: usize = 16;

fn system_resolver() -> DnsResolver {
    detached_resolver(Arc::new(|host, port| {
        (host.as_str(), port)
            .to_socket_addrs()
            .map(|addresses| addresses.take(17).collect())
            .map_err(|_| ())
    }))
}

fn detached_resolver(
    lookup: Arc<dyn Fn(String, u16) -> Result<Vec<SocketAddr>, ()> + Send + Sync>,
) -> DnsResolver {
    Arc::new(move |host, port| -> DnsAttempt {
        let mut in_flight = DNS_LOOKUPS_IN_FLIGHT.load(Ordering::Acquire);
        loop {
            if in_flight >= MAX_DNS_LOOKUPS_IN_FLIGHT {
                return Box::pin(async { Err(()) });
            }
            match DNS_LOOKUPS_IN_FLIGHT.compare_exchange_weak(
                in_flight,
                in_flight + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(current) => in_flight = current,
            }
        }
        let lookup = lookup.clone();
        let (send, receive) = tokio::sync::oneshot::channel();
        let spawned = std::thread::Builder::new()
            .name("thalion-mcp-dns".into())
            .spawn(move || {
                let result = lookup(host, port);
                DNS_LOOKUPS_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
                let _ = send.send(result);
            })
            .is_ok();
        if !spawned {
            DNS_LOOKUPS_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
        }
        Box::pin(async move {
            if !spawned {
                return Err(());
            }
            receive.await.map_err(|_| ())?
        })
    })
}

async fn resolve_public_peer(url: &Url, resolver: &DnsResolver) -> Option<SocketAddr> {
    let host = url
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']');
    let port = url.port_or_known_default()?;
    let addresses = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        tokio::time::timeout(Duration::from_secs(5), resolver(host.into(), port))
            .await
            .ok()?
            .ok()?
    };
    if addresses.is_empty()
        || addresses.len() > 16
        || addresses.iter().any(|address| {
            address.port() != port
                || !public_ip(address.ip())
                || matches!(address, SocketAddr::V6(ip) if ip.scope_id() != 0)
        })
    {
        return None;
    }
    addresses.first().copied()
}

pub(crate) struct HttpPeer {
    url: Url,
    resolver: DnsResolver,
    peer: tokio::sync::OnceCell<SocketAddr>,
    #[cfg(test)]
    fixture: Option<(bool, Option<Vec<u8>>)>,
}

impl HttpPeer {
    pub(crate) fn new(raw: &str) -> Option<Arc<Self>> {
        Some(Self::with_resolver(endpoint(raw)?, system_resolver()))
    }

    pub(crate) fn with_resolver(url: Url, resolver: DnsResolver) -> Arc<Self> {
        Arc::new(Self {
            url,
            resolver,
            peer: tokio::sync::OnceCell::new(),
            #[cfg(test)]
            fixture: None,
        })
    }

    pub(crate) fn fresh(&self) -> Arc<Self> {
        Arc::new(Self {
            url: self.url.clone(),
            resolver: self.resolver.clone(),
            peer: tokio::sync::OnceCell::new(),
            #[cfg(test)]
            fixture: self.fixture.clone(),
        })
    }

    pub(crate) async fn checked(&self) -> Option<SocketAddr> {
        self.peer
            .get_or_try_init(|| async {
                #[cfg(test)]
                if self.fixture.is_some() {
                    let host = self
                        .url
                        .host_str()
                        .ok_or(())?
                        .trim_start_matches('[')
                        .trim_end_matches(']');
                    let port = self.url.port_or_known_default().ok_or(())?;
                    if let Ok(ip) = host.parse() {
                        return Ok(SocketAddr::new(ip, port));
                    }
                    return tokio::time::timeout(
                        Duration::from_secs(5),
                        (self.resolver)(host.into(), port),
                    )
                    .await
                    .map_err(|_| ())?
                    .map_err(|_| ())?
                    .first()
                    .copied()
                    .ok_or(());
                }
                resolve_public_peer(&self.url, &self.resolver)
                    .await
                    .ok_or(())
            })
            .await
            .ok()
            .copied()
    }

    pub(crate) fn endpoint(&self) -> &Url {
        &self.url
    }

    #[cfg(test)]
    pub(crate) fn is_test_fixture(&self) -> bool {
        self.fixture.is_some()
    }

    pub(crate) async fn pinned_client(&self) -> Option<(Client, SocketAddr)> {
        let pinned = self.checked().await?;
        let mut builder = safe_builder().https_only(true);
        if let Some(host) = dns_override_host(&self.url) {
            builder = builder.resolve(host, pinned);
        }
        #[cfg(test)]
        let builder = if let Some((https, root)) = &self.fixture {
            let builder = builder.https_only(*https);
            if let Some(root) = root {
                builder.add_root_certificate(reqwest::Certificate::from_pem(root).ok()?)
            } else {
                builder
            }
        } else {
            builder
        };
        Some((builder.build().ok()?, pinned))
    }

    #[cfg(test)]
    pub(crate) fn fixture(raw: &str, https: bool, root: Option<Vec<u8>>) -> Option<Arc<Self>> {
        let mut peer = Self::with_resolver(Url::parse(raw).ok()?, system_resolver());
        Arc::get_mut(&mut peer)?.fixture = Some((https, root));
        Some(peer)
    }
}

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
            .map(|binding| Some((binding.directory, HttpPeer::new(&binding.endpoint)?)))
            .collect();
        create_pool(bindings?, None)
    }

    /// Create a lazy HTTPS connection that requires the bound account's keyring token.
    pub fn authenticated_https(binding: AuthenticatedHttpBinding) -> Option<AuthenticatedHttpPool> {
        AuthenticatedHttpPool::new(binding)
    }
}

/// Return whether a URL is a syntactically safe public HTTPS endpoint.
///
/// This checks the literal address policy only. Connections also resolve and
/// validate every DNS answer before reading credentials or opening sockets.
pub fn is_public_https_endpoint(raw: &str) -> bool {
    if raw.is_empty()
        || raw.len() > 2048
        || !raw.starts_with("https://")
        || raw.contains('\\')
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return false;
    }
    let Some(authority) = raw
        .strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next())
    else {
        return false;
    };
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "https"
        || !url.has_host()
        || url.username() != ""
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port() == Some(0)
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        public_ip(ip)
    } else {
        public_name(host)
    }
}

pub(crate) fn endpoint(raw: &str) -> Option<Url> {
    is_public_https_endpoint(raw)
        .then(|| Url::parse(raw).ok())
        .flatten()
}

fn public_name(host: &str) -> bool {
    const RESERVED: [&str; 7] = [
        "localhost",
        "local",
        "internal",
        "invalid",
        "test",
        "onion",
        "arpa",
    ];
    let host = host.to_ascii_lowercase();
    if host.len() > 253 || host.ends_with('.') {
        return false;
    }
    let mut labels = host.split('.');
    let Some(tld) = host.rsplit('.').next() else {
        return false;
    };
    if labels.clone().count() < 2
        || !tld.bytes().any(|byte| byte.is_ascii_alphabetic())
        || RESERVED
            .iter()
            .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
    {
        return false;
    }
    labels.all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label.as_bytes()[0].is_ascii_alphanumeric()
            && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
            && label
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    })
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(address) => {
            let [a, b, c, _] = address.octets();
            !matches!(
                (a, b, c),
                (0 | 10 | 127 | 224..=255, _, _)
                    | (100, 64..=127, _)
                    | (169, 254, _)
                    | (172, 16..=31, _)
                    | (192, 0, 0 | 2)
                    | (192, 31, 196)
                    | (192, 52, 193)
                    | (192, 88, 99)
                    | (192, 168, _)
                    | (192, 175, 48)
                    | (198, 18 | 19, _)
                    | (198, 51, 100)
                    | (203, 0, 113)
            ) && !address.is_broadcast()
        }
        IpAddr::V6(address) => {
            if let Some(mapped) = address.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(mapped));
            }
            let [first, second, _, _, _, _, _, _] = address.segments();
            (0x2000..0x4000).contains(&first)
                && !(first == 0x2001 && (second <= 0x01ff || second == 0x0db8))
                && first != 0x2002
                && !(first == 0x3fff && second & 0xf000 == 0)
        }
    }
}

fn dns_override_host(url: &Url) -> Option<&str> {
    let host = url.host_str()?;
    let literal = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
        .parse::<IpAddr>()
        .is_ok();
    (!literal).then_some(host)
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
    bindings: Vec<(DirectoryBinding, Arc<HttpPeer>)>,
    credential: Option<(Arc<dyn McpCredentialStore>, String)>,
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
            let peer = endpoints.get(&binding.local_id).cloned();
            let credential = credential.clone();
            Box::pin(async move {
                let peer = peer?;
                let (client, pinned) = peer.pinned_client().await?;
                let url = peer.url.clone();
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
                    Some(pinned),
                );
                let transport = StreamableHttpClientTransport::with_client(adapter, config);
                DirectoryConnection::attach_transport(transport, binding, snapshot).await
            })
        },
    )
}

#[cfg(test)]
mod pinning_tests;
#[cfg(test)]
mod tests;
