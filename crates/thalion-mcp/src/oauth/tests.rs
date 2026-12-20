use std::{
    io::{self, BufRead},
    pin::Pin,
    process::{Child, Command, Stdio},
    task::{Context, Poll},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Url;
use serde_json::json;
use tokio::{io::AsyncWriteExt, net::TcpStream as AsyncTcpStream};

use super::*;
use crate::http::HttpPeer;

#[test]
fn pkce_s256_matches_rfc_7636_appendix_b() {
    let verifier = OAuthCodeVerifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into());
    assert_eq!(
        pkce_challenge(&verifier),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn generated_pkce_values_are_random_and_redacted() {
    let first = OAuthPkce::generate().unwrap();
    let second = OAuthPkce::generate().unwrap();
    assert_eq!(first.verifier().0.len(), 43);
    assert_eq!(first.state().0.len(), 43);
    for value in [&first.verifier().0, &first.state().0, &first.challenge] {
        assert!(
            value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        );
    }
    assert_ne!(first.verifier().0, second.verifier().0);
    assert_ne!(first.state().0, second.state().0);
    assert!(!format!("{first:?}").contains(&first.verifier().0));
    assert!(!format!("{first:?}").contains(&first.state().0));
    assert!(!format!("{:?}", first.verifier()).contains(&first.verifier().0));
    assert!(!format!("{:?}", first.state()).contains(&first.state().0));
}

#[test]
fn authorization_url_rejects_unsafe_endpoint_and_fields() {
    let pkce = OAuthPkce::generate().unwrap();
    for endpoint in [
        "http://auth.example.com/a",
        "https://127.0.0.1/a",
        "https://10.0.0.1/a",
        "https://user@auth.example.com/a",
        "https://auth.example.com/a#fragment",
        "https://auth.example.com/a\n",
    ] {
        assert_eq!(
            pkce.authorization_url(
                endpoint,
                "client",
                "http://127.0.0.1:43123/callback",
                None,
                None
            ),
            Err(OAuthError::InvalidEndpoint)
        );
    }
    assert!(
        pkce.authorization_url(
            "https://auth.example.com/a",
            "bad\nclient",
            "http://127.0.0.1:43123/callback",
            None,
            None
        )
        .is_err()
    );
    assert!(
        pkce.authorization_url(
            "https://auth.example.com/a",
            "client",
            "http://127.1:43123/callback",
            None,
            None
        )
        .is_err()
    );
    let url = pkce
        .authorization_url(
            "https://auth.example.com/authorize",
            "desktop client",
            "http://127.0.0.1:43123/callback",
            Some("read profile"),
            Some("https://api.example.com/resource?tenant=work"),
        )
        .unwrap();
    let params: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(
        params.get("response_type").map(String::as_str),
        Some("code")
    );
    assert_eq!(
        params.get("client_id").map(String::as_str),
        Some("desktop client")
    );
    assert_eq!(
        params.get("redirect_uri").map(String::as_str),
        Some("http://127.0.0.1:43123/callback")
    );
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(
        params.get("code_challenge").map(String::as_str),
        Some(pkce.challenge.as_str())
    );
    assert_eq!(
        params.get("scope").map(String::as_str),
        Some("read profile")
    );
    assert_eq!(
        params.get("resource").map(String::as_str),
        Some("https://api.example.com/resource?tenant=work")
    );
    assert!(
        pkce.authorization_url(
            "https://auth.example.com/authorize",
            "client",
            "http://127.0.0.1:43123/callback",
            Some("read\nwrite"),
            None,
        )
        .is_err()
    );
    for resource in [
        "http://resource.example.com/a",
        "https://user@resource.example.com/a",
        "https://resource.example.com/a#fragment",
    ] {
        assert!(
            pkce.authorization_url(
                "https://auth.example.com/authorize",
                "client",
                "http://127.0.0.1:43123/callback",
                None,
                Some(resource)
            )
            .is_err()
        );
    }
    assert!(
        pkce.authorization_url(
            "https://auth.example.com/a",
            "client",
            "http://example.com/callback",
            None,
            None
        )
        .is_err()
    );
}

#[tokio::test]
async fn loopback_callback_checks_host_state_and_sends_safe_headers() {
    let listener =
        OAuthLoopbackListener::bind_with_success_page("授权完成 <check>", "可关闭窗口 & 返回应用")
            .await
            .unwrap();
    let authority = Url::parse(listener.redirect_uri())
        .unwrap()
        .authority()
        .to_owned();
    let expected = OAuthState("fixture-state".into());
    let task = tokio::spawn(async move {
        listener
            .wait_for_callback(&expected, Duration::from_secs(2))
            .await
    });
    let request = format!(
        "GET /callback?state=fixture-state&code=fixture-code HTTP/1.1\r\nHost: {authority}\r\n\r\n"
    );
    let response = send_callback(&authority, &request).await;
    for header in [
        "Content-Type: text/html; charset=utf-8",
        "Cache-Control: no-store",
        "Referrer-Policy: no-referrer",
        "X-Content-Type-Options: nosniff",
        "Content-Security-Policy: default-src 'none'",
    ] {
        assert!(response.contains(header));
    }
    assert!(!response.contains("fixture-code"));
    assert!(!response.contains("fixture-state"));
    assert!(response.contains("授权完成 &lt;check&gt;"));
    assert!(response.contains("可关闭窗口 &amp; 返回应用"));
    assert!(!format!("{:?}", task.await.unwrap().unwrap()).contains("fixture-code"));
}

#[tokio::test]
async fn loopback_rejects_host_method_duplicates_and_state_mismatch() {
    for (request_template, expected) in [
        (
            "GET /callback?state=s&code=c HTTP/1.1\r\nHost: wrong\r\n\r\n",
            OAuthError::InvalidCallback,
        ),
        (
            "POST /callback?state=s&code=c HTTP/1.1\r\nHost: {authority}\r\n\r\n",
            OAuthError::InvalidCallback,
        ),
        (
            "GET /callback?state=s&state=s&code=c HTTP/1.1\r\nHost: {authority}\r\n\r\n",
            OAuthError::InvalidCallback,
        ),
        (
            "GET /callback?state=s&code=c&code=d HTTP/1.1\r\nHost: {authority}\r\n\r\n",
            OAuthError::InvalidCallback,
        ),
        (
            "GET /callback?state=wrong&code=c HTTP/1.1\r\nHost: {authority}\r\n\r\n",
            OAuthError::StateMismatch,
        ),
        (
            "GET /callback?code=c HTTP/1.1\r\nHost: {authority}\r\n\r\n",
            OAuthError::StateMismatch,
        ),
        (
            "GET /callback?state=s&error=access_denied&error=provider_failure HTTP/1.1\r\nHost: {authority}\r\n\r\n",
            OAuthError::InvalidCallback,
        ),
        (
            "GET /callback?state=s%00&code=c HTTP/1.1\r\nHost: {authority}\r\n\r\n",
            OAuthError::InvalidCallback,
        ),
        (
            "GET /callback?state=s&code= HTTP/1.1\r\nHost: {authority}\r\n\r\n",
            OAuthError::InvalidCallback,
        ),
        (
            "GET //other-host/callback?state=s&code=c HTTP/1.1\r\nHost: {authority}\r\n\r\n",
            OAuthError::InvalidCallback,
        ),
        (
            "GET /callback#fragment?state=s&code=c HTTP/1.1\r\nHost: {authority}\r\n\r\n",
            OAuthError::InvalidCallback,
        ),
    ] {
        let listener = OAuthLoopbackListener::bind().await.unwrap();
        let authority = Url::parse(listener.redirect_uri())
            .unwrap()
            .authority()
            .to_owned();
        let task = tokio::spawn(async move {
            listener
                .wait_for_callback(&OAuthState("s".into()), Duration::from_secs(2))
                .await
        });
        let response = send_callback(
            &authority,
            &request_template.replace("{authority}", &authority),
        )
        .await;
        assert!(
            response.starts_with("HTTP/1.1 400") || response.starts_with("HTTP/1.1 405"),
            "unexpected callback response: {response:?}"
        );
        assert_eq!(task.await.unwrap().unwrap_err(), expected);
    }
}

#[tokio::test]
async fn loopback_handles_favicon_denial_unknown_path_and_timeout() {
    let listener = OAuthLoopbackListener::bind().await.unwrap();
    let authority = Url::parse(listener.redirect_uri())
        .unwrap()
        .authority()
        .to_owned();
    let task = tokio::spawn(async move {
        listener
            .wait_for_callback(&OAuthState("s".into()), Duration::from_secs(2))
            .await
    });
    let favicon = format!("GET /favicon.ico HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    assert!(
        send_callback(&authority, &favicon)
            .await
            .starts_with("HTTP/1.1 404")
    );
    let unknown = format!("GET /other HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    assert!(
        send_callback(&authority, &unknown)
            .await
            .starts_with("HTTP/1.1 404")
    );
    let denied = format!(
        "GET /callback?state=s&error=access_denied&error_description=fixture-description HTTP/1.1\r\nHost: {authority}\r\n\r\n"
    );
    let response = send_callback(&authority, &denied).await;
    assert!(!response.contains("fixture-description"));
    assert_eq!(
        task.await.unwrap().unwrap_err(),
        OAuthError::AuthorizationDenied
    );
    let listener = OAuthLoopbackListener::bind().await.unwrap();
    let authority = Url::parse(listener.redirect_uri())
        .unwrap()
        .authority()
        .to_owned();
    let task = tokio::spawn(async move {
        listener
            .wait_for_callback(&OAuthState("s".into()), Duration::from_secs(2))
            .await
    });
    let rejected = format!(
        "GET /callback?state=s&error=provider_failure&error_description=secret-description HTTP/1.1\r\nHost: {authority}\r\n\r\n"
    );
    let response = send_callback(&authority, &rejected).await;
    assert!(!response.contains("secret-description"));
    assert_eq!(
        task.await.unwrap().unwrap_err(),
        OAuthError::ProviderRejected
    );
    let listener = OAuthLoopbackListener::bind().await.unwrap();
    assert!(matches!(
        listener
            .wait_for_callback(&OAuthState("s".into()), Duration::from_millis(20))
            .await,
        Err(OAuthError::CallbackTimeout)
    ));
}

#[tokio::test]
async fn loopback_rejects_oversized_request_headers() {
    let listener = OAuthLoopbackListener::bind().await.unwrap();
    let authority = Url::parse(listener.redirect_uri())
        .unwrap()
        .authority()
        .to_owned();
    let task = tokio::spawn(async move {
        listener
            .wait_for_callback(&OAuthState("s".into()), Duration::from_secs(2))
            .await
    });
    let request = format!(
        "GET /callback HTTP/1.1\r\nHost: {authority}\r\nX-Fill: {}\r\n\r\n",
        "a".repeat(9000)
    );
    let response = send_callback_prefix(&authority, &request, 8 * 1024).await;
    assert!(response.starts_with("HTTP/1.1 431") || response.starts_with("HTTP/1.1 400"));
    for header in [
        "Cache-Control: no-store",
        "Referrer-Policy: no-referrer",
        "X-Content-Type-Options: nosniff",
        "Content-Security-Policy: default-src 'none'",
    ] {
        assert!(response.contains(header), "missing {header}");
    }
    assert_eq!(
        task.await.unwrap().unwrap_err(),
        OAuthError::InvalidCallback
    );
}

#[tokio::test]
async fn loopback_rejects_oversized_query_and_malformed_request_line() {
    for request_target in [
        format!("GET /callback?state=s&code={} HTTP/1.1", "a".repeat(2100)),
        "GET /callback HTTP/1.0".to_owned(),
    ] {
        let listener = OAuthLoopbackListener::bind().await.unwrap();
        let authority = Url::parse(listener.redirect_uri())
            .unwrap()
            .authority()
            .to_owned();
        let task = tokio::spawn(async move {
            listener
                .wait_for_callback(&OAuthState("s".into()), Duration::from_secs(2))
                .await
        });
        let request = format!("{request_target}\r\nHost: {authority}\r\n\r\n");
        let response = send_callback(&authority, &request).await;
        assert!(response.starts_with("HTTP/1.1 400"));
        assert_eq!(
            task.await.unwrap().unwrap_err(),
            OAuthError::InvalidCallback
        );
    }
}

#[test]
fn token_types_and_errors_are_redacted() {
    let code = OAuthAuthorizationCode("fixture-code-value".into());
    let verifier = OAuthCodeVerifier("fixture-verifier-value".into());
    let state = OAuthState("fixture-state-value".into());
    let tokens = OAuthTokenResponse {
        access_token: crate::McpSecretToken::new("fixture-access-token").unwrap(),
        refresh_token: Some(crate::McpSecretToken::new("fixture-refresh-token").unwrap()),
        expires_in: Some(60),
        scope: Some("read".into()),
    };
    assert!(!format!("{code:?}").contains("fixture-code-value"));
    assert!(!format!("{verifier:?}").contains("fixture-verifier-value"));
    assert!(!format!("{state:?}").contains("fixture-state-value"));
    let rendered = format!("{tokens:?}");
    assert!(!rendered.contains("fixture-access-token"));
    assert!(!rendered.contains("fixture-refresh-token"));
    let error = OAuthError::TokenExchangeFailed;
    assert!(!format!("{error:?} {error}").contains("fixture-"));
}

#[tokio::test]
async fn offline_tls_exchange_and_refresh_are_pinned_and_parse_bearer_response() {
    let fixture = TlsTokenFixture::start(200, json!({"access_token":"fixture-access-token","refresh_token":"fixture-refresh-token","token_type":"bEaReR","expires_in":3600,"scope":"read write"}).to_string()).await;
    let response = exchange_authorization_code_with_peer(
        fixture.peer(),
        &fixture.endpoint(),
        "client",
        OAuthAuthorizationCode("fixture-code".into()),
        &OAuthCodeVerifier("fixture-verifier".into()),
        "http://127.0.0.1:43123/callback",
        None,
    )
    .await
    .unwrap();
    assert_eq!(response.access_token.expose(), "fixture-access-token");
    assert_eq!(
        response.refresh_token.unwrap().expose(),
        "fixture-refresh-token"
    );
    assert_eq!(response.expires_in, Some(3600));
    let form = std::fs::read_to_string(&fixture.request_path).unwrap();
    for field in [
        "grant_type=authorization_code",
        "code=fixture-code",
        "redirect_uri=http%3A%2F%2F127.0.0.1%3A43123%2Fcallback",
        "client_id=client",
        "code_verifier=fixture-verifier",
    ] {
        assert!(form.contains(field), "missing token form field {field}");
    }

    let fixture = TlsTokenFixture::start(
        200,
        json!({"access_token":"fixture-refreshed-token","token_type":"Bearer"}).to_string(),
    )
    .await;
    let response = refresh_access_token_with_peer(
        fixture.peer(),
        &fixture.endpoint(),
        "client",
        &crate::McpSecretToken::new("fixture-refresh").unwrap(),
        Some("read"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(response.access_token.expose(), "fixture-refreshed-token");
    let form = std::fs::read_to_string(&fixture.request_path).unwrap();
    for field in [
        "grant_type=refresh_token",
        "refresh_token=fixture-refresh",
        "client_id=client",
        "scope=read",
    ] {
        assert!(form.contains(field), "missing refresh form field {field}");
    }
}

#[tokio::test]
async fn token_exchange_rejects_errors_redirect_non_bearer_and_oversized_body_without_leaks() {
    for (status, body, expected) in [
        (
            302,
            "redirect-fixture-body".to_owned(),
            OAuthError::TokenExchangeFailed,
        ),
        (
            400,
            "provider-error-fixture".to_owned(),
            OAuthError::TokenExchangeFailed,
        ),
        (
            401,
            "unauthorized-fixture".to_owned(),
            OAuthError::TokenExchangeFailed,
        ),
        (
            500,
            "server-error-fixture".to_owned(),
            OAuthError::TokenExchangeFailed,
        ),
        (
            200,
            json!({"access_token":"fixture-token","token_type":"Mac"}).to_string(),
            OAuthError::InvalidTokenResponse,
        ),
        (
            200,
            "malformed-json-fixture".to_owned(),
            OAuthError::InvalidTokenResponse,
        ),
    ] {
        let fixture = TlsTokenFixture::start(status, body.clone()).await;
        let result = exchange_authorization_code_with_peer(
            fixture.peer(),
            &fixture.endpoint(),
            "client",
            OAuthAuthorizationCode("fixture-code".into()),
            &OAuthCodeVerifier("fixture-verifier".into()),
            "http://127.0.0.1:43123/callback",
            None,
        )
        .await;
        let error = result.unwrap_err();
        assert_eq!(error, expected);
        assert!(!format!("{error:?} {error}").contains(&body));
    }
    let fixture = TlsTokenFixture::start(
        200,
        format!(
            "{{\"access_token\":\"{}\",\"token_type\":\"Bearer\"}}",
            "x".repeat(MAX_TOKEN_RESPONSE_BYTES + 1)
        ),
    )
    .await;
    assert_eq!(
        exchange_authorization_code_with_peer(
            fixture.peer(),
            &fixture.endpoint(),
            "client",
            OAuthAuthorizationCode("fixture-code".into()),
            &OAuthCodeVerifier("fixture-verifier".into()),
            "http://127.0.0.1:43123/callback",
            None
        )
        .await
        .unwrap_err(),
        OAuthError::ResponseTooLarge
    );
}

#[tokio::test]
async fn public_token_exchange_rejects_non_public_endpoints_before_network() {
    for endpoint in [
        "http://auth.example.com/token",
        "https://127.0.0.1/token",
        "https://user@auth.example.com/token",
    ] {
        assert!(matches!(
            exchange_authorization_code(
                endpoint,
                "client",
                OAuthAuthorizationCode("fixture-code".into()),
                &OAuthCodeVerifier("fixture-verifier".into()),
                "http://127.0.0.1:43123/callback",
                None
            )
            .await,
            Err(OAuthError::InvalidEndpoint)
        ));
    }
}

async fn send_callback(authority: &str, request: &str) -> String {
    let port = authority
        .rsplit(':')
        .next()
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let mut stream = AsyncTcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(1),
        tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut response),
    )
    .await
    .unwrap()
    .unwrap();
    String::from_utf8(response).unwrap()
}

async fn send_callback_prefix(authority: &str, request: &str, bytes: usize) -> String {
    let port = authority
        .rsplit(':')
        .next()
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let mut stream = AsyncTcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream
        .write_all(&request.as_bytes()[..bytes])
        .await
        .unwrap();
    let mut response = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(1),
        tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut response),
    )
    .await
    .unwrap()
    .unwrap();
    String::from_utf8(response).unwrap()
}

struct TlsTokenFixture {
    child: Child,
    port: u16,
    _directory: tempfile::TempDir,
    request_path: std::path::PathBuf,
}

impl TlsTokenFixture {
    async fn start(status: u16, body: String) -> Self {
        const CA_DER: &[u8] = include_bytes!("../../tests/fixtures/mcp-test-ca.der");
        const SERVER_DER: &[u8] = include_bytes!("../../tests/fixtures/mcp-test-server.der");
        const SERVER_KEY: &[u8] = include_bytes!("../../tests/fixtures/mcp-test-server-key.der");
        let dir = tempfile::tempdir().unwrap();
        let cert = dir.path().join("server.pem");
        let key = dir.path().join("server-key.pem");
        let ca = dir.path().join("ca.pem");
        let response = dir.path().join("response.json");
        let request_path = dir.path().join("request.form");
        std::fs::write(&cert, pem("CERTIFICATE", SERVER_DER)).unwrap();
        std::fs::write(&key, pem("PRIVATE KEY", SERVER_KEY)).unwrap();
        std::fs::write(&ca, pem("CERTIFICATE", CA_DER)).unwrap();
        std::fs::write(&response, body).unwrap();
        let script = r#"import http.server, ssl, sys
status, cert, key, body, request = int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
class Handler(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_POST(self):
  data=self.rfile.read(int(self.headers.get('Content-Length','0'))); open(request,'wb').write(data)
  payload=open(body,'rb').read(); self.send_response(status); self.send_header('Content-Type','application/json')
  if status==302: self.send_header('Location','/redirect')
  self.send_header('Content-Length',str(len(payload))); self.end_headers(); self.wfile.write(payload)
server=http.server.HTTPServer(('127.0.0.1',0),Handler); context=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); context.load_cert_chain(cert,key); server.socket=context.wrap_socket(server.socket,server_side=True); print(server.server_address[1],flush=True); server.serve_forever()"#;
        let python = if cfg!(windows) { "python" } else { "python3" };
        let mut child = Command::new(python)
            .arg("-c")
            .arg(script)
            .arg(status.to_string())
            .arg(&cert)
            .arg(&key)
            .arg(&response)
            .arg(&request_path)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut reader = std::io::BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let port = line.trim().parse().unwrap();
        Self {
            child,
            port,
            _directory: dir,
            request_path,
        }
    }
    fn endpoint(&self) -> String {
        format!("https://127.0.0.1:{}/token", self.port)
    }
    fn peer(&self) -> std::sync::Arc<HttpPeer> {
        HttpPeer::fixture(
            &self.endpoint(),
            true,
            Some(
                pem(
                    "CERTIFICATE",
                    include_bytes!("../../tests/fixtures/mcp-test-ca.der"),
                )
                .into_bytes(),
            ),
        )
        .unwrap()
    }
}

impl Drop for TlsTokenFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pem(label: &str, der: &[u8]) -> String {
    let encoded = STANDARD.encode(der);
    let mut output = format!("-----BEGIN {label}-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        output.push_str(std::str::from_utf8(chunk).unwrap());
        output.push('\n');
    }
    output.push_str(&format!("-----END {label}-----\n"));
    output
}

#[test]
fn review_resource_rejects_non_public_hosts_and_preserves_queries() {
    for resource in [
        "https://127.0.0.1/resource",
        "https://10.0.0.1/resource",
        "https://169.254.169.254/resource",
        "https://[::1]/resource",
        "https://[::ffff:127.0.0.1]/resource",
        "https://127.0.0.1/resource?tenant=work",
        "https://localhost/resource",
        "https://service.internal/resource",
        "https://api.example.com:0/resource",
    ] {
        assert_eq!(
            validate_resource(resource),
            Err(OAuthError::InvalidParameter),
            "{resource}"
        );
    }
    assert!(validate_resource("https://api.example.com/resource").is_ok());
    assert!(validate_resource("https://api.example.com/resource?tenant=work").is_ok());
}

#[tokio::test]
async fn callback_response_write_failures_preserve_the_callback_result() {
    let mut writer = FailingWriter;
    assert_eq!(
        finish_callback_error(&mut writer, 400, OAuthError::StateMismatch).await,
        OAuthError::StateMismatch
    );
    let code = finish_callback_success(
        &mut writer,
        "localized page",
        OAuthAuthorizationCode("fixture-code".into()),
    )
    .await;
    assert_eq!(code.0, "fixture-code");
}

struct FailingWriter;

impl tokio::io::AsyncWrite for FailingWriter {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(io::Error::from(io::ErrorKind::BrokenPipe)))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn review_authorization_endpoint_rejects_all_existing_queries() {
    let pkce = OAuthPkce::generate().unwrap();
    for query in [
        "state=other",
        "code_challenge=other",
        "response_type=token",
        "client_id=other",
        "tenant=work",
    ] {
        assert_eq!(
            pkce.authorization_url(
                &format!("https://auth.example.com/authorize?{query}"),
                "client",
                "http://127.0.0.1:43123/callback",
                None,
                None
            ),
            Err(OAuthError::InvalidEndpoint)
        );
    }
}

#[test]
fn review_token_debug_redacts_provider_controlled_scope() {
    let response = OAuthTokenResponse {
        access_token: McpSecretToken::new("fixture-sensitive-value").unwrap(),
        refresh_token: None,
        expires_in: None,
        scope: Some("fixture-sensitive-value".into()),
    };
    assert!(!format!("{response:?}").contains("fixture-sensitive-value"));
}

#[tokio::test]
async fn review_empty_preconnection_does_not_abort_authorization() {
    let listener = OAuthLoopbackListener::bind().await.unwrap();
    let authority = Url::parse(listener.redirect_uri())
        .unwrap()
        .authority()
        .to_owned();
    let mut empty = AsyncTcpStream::connect(&authority).await.unwrap();
    empty.shutdown().await.unwrap();
    let task = tokio::spawn(async move {
        listener
            .wait_for_callback(&OAuthState("s".into()), Duration::from_secs(3))
            .await
    });
    let request =
        format!("GET /callback?state=s&code=fixture-code HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    let _ = send_callback(&authority, &request).await;
    assert_eq!(task.await.unwrap().unwrap().0, "fixture-code");
}

#[tokio::test]
async fn review_idle_preconnection_cannot_block_a_later_callback() {
    let listener = OAuthLoopbackListener::bind().await.unwrap();
    let authority = Url::parse(listener.redirect_uri())
        .unwrap()
        .authority()
        .to_owned();
    let _idle = AsyncTcpStream::connect(&authority).await.unwrap();
    let task = tokio::spawn(async move {
        listener
            .wait_for_callback_with_read_timeout(
                &OAuthState("s".into()),
                Duration::from_secs(2),
                Duration::from_millis(25),
            )
            .await
    });
    let mut callback = AsyncTcpStream::connect(&authority).await.unwrap();
    callback
        .write_all(
            format!(
                "GET /callback?state=s&code=fixture-code HTTP/1.1\r\nHost: {authority}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    assert_eq!(task.await.unwrap().unwrap().0, "fixture-code");
}

#[tokio::test]
async fn review_error_responses_all_have_safe_headers() {
    for (method, path, host, expected_status) in [
        ("GET", "/callback?state=wrong", "{authority}", "400"),
        ("POST", "/callback?state=s", "{authority}", "405"),
        ("GET", "/favicon.ico", "{authority}", "404"),
    ] {
        let listener = OAuthLoopbackListener::bind().await.unwrap();
        let authority = Url::parse(listener.redirect_uri())
            .unwrap()
            .authority()
            .to_owned();
        let task = tokio::spawn(async move {
            listener
                .wait_for_callback(&OAuthState("s".into()), Duration::from_secs(2))
                .await
        });
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\n\r\n",
            host.replace("{authority}", &authority)
        );
        let response = send_callback(&authority, &request).await;
        task.abort();
        assert!(response.starts_with(&format!("HTTP/1.1 {expected_status}")));
        for header in [
            "Cache-Control: no-store",
            "Referrer-Policy: no-referrer",
            "X-Content-Type-Options: nosniff",
            "Content-Security-Policy: default-src 'none'",
        ] {
            assert!(
                response.contains(header),
                "missing {header} on {expected_status}"
            );
        }
    }
}

#[tokio::test]
async fn review_token_exchange_rejects_invalid_json_field_shapes() {
    for body in [
        json!([]),
        json!(null),
        json!("fixture-value"),
        json!({"access_token":"fixture-access", "token_type":"Bearer", "refresh_token":""}),
        json!({"access_token":"fixture-access", "token_type":"Bearer", "expires_in":-1}),
        json!({"access_token":"fixture-access", "token_type":"Bearer", "expires_in":"60"}),
    ] {
        let fixture = TlsTokenFixture::start(200, body.to_string()).await;
        assert_eq!(
            exchange_authorization_code_with_peer(
                fixture.peer(),
                &fixture.endpoint(),
                "client",
                OAuthAuthorizationCode("fixture-code".into()),
                &OAuthCodeVerifier("fixture-verifier".into()),
                "http://127.0.0.1:43123/callback",
                None
            )
            .await
            .unwrap_err(),
            OAuthError::InvalidTokenResponse
        );
    }
}
