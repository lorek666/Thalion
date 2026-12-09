//! Fixed TLS transport. Tests replace this crate-private seam, never the policy.

use std::net::SocketAddr;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, CONTENT_TYPE};

use super::{Failure, MAX_ADDRESSES, Target};

pub(super) struct PublicPeer(pub(super) SocketAddr);

pub(super) struct Response {
    pub(super) status: u16,
    pub(super) media_label: &'static str,
    pub(super) declared_len: Option<u64>,
    pub(super) body: Box<dyn Body>,
}

pub(super) struct Chunk {
    pub(super) bytes: Vec<u8>,
    pub(super) more: bool,
}

#[async_trait]
pub(super) trait Body: Send {
    async fn next(&mut self, remaining: usize) -> Result<Option<Chunk>, Failure>;
}

#[async_trait]
pub(super) trait HttpsTransport: Send + Sync {
    async fn addresses(&self, host: &str) -> Result<Vec<SocketAddr>, Failure>;
    async fn get(
        &self,
        target: &Target,
        peer: PublicPeer,
        timeout: Duration,
    ) -> Result<Response, Failure>;
}

pub(super) struct DirectHttps;

#[async_trait]
impl HttpsTransport for DirectHttps {
    async fn addresses(&self, host: &str) -> Result<Vec<SocketAddr>, Failure> {
        Ok(tokio::net::lookup_host((host, 443))
            .await
            .map_err(|_| Failure::Network)?
            .take(MAX_ADDRESSES + 1)
            .collect())
    }

    async fn get(
        &self,
        target: &Target,
        peer: PublicPeer,
        timeout: Duration,
    ) -> Result<Response, Failure> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .https_only(true)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .timeout(timeout)
            .resolve(&target.host, peer.0)
            .build()
            .map_err(|_| Failure::Network)?;
        let response = client
            .get(target.url.clone())
            .header(ACCEPT, "text/plain, text/html, application/json")
            .header(ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(classify)?;
        if response.url() != &target.url || response.remote_addr() != Some(peer.0) {
            return Err(Failure::Denied);
        }
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|val| val.to_str().ok())
            .and_then(|val| val.split(';').next());
        // Only a normalized category is returned, never arbitrary headers.
        let media_label = match content_type {
            Some("text/plain") => "text/plain",
            Some("text/html") => "text/html",
            Some("application/json") => "application/json",
            _ => "other",
        };
        Ok(Response {
            status,
            media_label,
            declared_len: response.content_length(),
            body: Box::new(response),
        })
    }
}

#[async_trait]
impl Body for reqwest::Response {
    async fn next(&mut self, remaining: usize) -> Result<Option<Chunk>, Failure> {
        Ok(self.chunk().await.map_err(classify)?.map(|chunk| Chunk {
            bytes: chunk[..chunk.len().min(remaining)].to_vec(),
            more: chunk.len() > remaining,
        }))
    }
}

fn classify(error: reqwest::Error) -> Failure {
    if error.is_timeout() {
        Failure::Timeout
    } else {
        Failure::Network
    }
}
