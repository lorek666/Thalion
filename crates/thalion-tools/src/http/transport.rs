//! Fixed TLS transport. Tests replace this crate-private seam, never the policy.

use std::net::SocketAddr;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, HeaderMap};

use super::{Failure, MAX_ADDRESSES, ReadFormat, Target};

pub(super) struct PublicPeer(pub(super) SocketAddr);

pub(super) struct Response {
    pub(super) status: u16,
    pub(super) media: Media,
    pub(super) identity_encoded: bool,
    pub(super) declared_len: Option<u64>,
    pub(super) body: Box<dyn Body>,
}

impl From<reqwest::Response> for Response {
    fn from(response: reqwest::Response) -> Self {
        Self {
            status: response.status().as_u16(),
            media: Media::from_headers(response.headers()),
            identity_encoded: identity_encoded(response.headers()),
            declared_len: response.content_length(),
            body: Box::new(response),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Media {
    Plain,
    Html,
    HtmlOtherCharset,
    Json,
    Other,
}

impl Media {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Plain => "text/plain",
            Self::Html | Self::HtmlOtherCharset => "text/html",
            Self::Json => "application/json",
            Self::Other => "other",
        }
    }

    pub(super) fn from_headers(headers: &HeaderMap) -> Self {
        let mut values = headers.get_all(CONTENT_TYPE).iter();
        let Some(value) = values.next().and_then(|header| header.to_str().ok()) else {
            return Self::Other;
        };
        if values.next().is_some() {
            return Self::Other;
        }
        let mime = value.split(';').next().unwrap_or_default().trim();
        if mime.eq_ignore_ascii_case("text/html") {
            if crate::web::utf8_content_type(value) {
                Self::Html
            } else {
                Self::HtmlOtherCharset
            }
        } else if mime.eq_ignore_ascii_case("text/plain") {
            Self::Plain
        } else if mime.eq_ignore_ascii_case("application/json") {
            Self::Json
        } else {
            Self::Other
        }
    }
}

fn identity_encoded(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(CONTENT_ENCODING).iter();
    values.next().is_none_or(|header| {
        header
            .to_str()
            .is_ok_and(|value| value.trim().eq_ignore_ascii_case("identity"))
    }) && values.next().is_none()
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
        format: ReadFormat,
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
        format: ReadFormat,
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
            .header(ACCEPT, format.accept())
            .header(ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(classify)?;
        if response.url() != &target.url || response.remote_addr() != Some(peer.0) {
            return Err(Failure::Denied);
        }
        // Carry only typed classifications, never arbitrary headers.
        Ok(response.into())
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

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderValue;

    use super::*;

    #[test]
    fn t16_only_typed_unambiguous_representations_are_classified_as_utf8_html() {
        let mut headers = HeaderMap::new();
        assert!(matches!(Media::from_headers(&headers), Media::Other));
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("Text/HTML; Charset=\"UTF-8\""),
        );
        assert!(matches!(Media::from_headers(&headers), Media::Html));
        assert!(identity_encoded(&headers));
        headers.append(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        assert!(matches!(Media::from_headers(&headers), Media::Other));
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=windows-1252"),
        );
        assert!(matches!(
            Media::from_headers(&headers),
            Media::HtmlOtherCharset
        ));
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert!(!identity_encoded(&headers));
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("identity"));
        assert!(identity_encoded(&headers));
    }
}
