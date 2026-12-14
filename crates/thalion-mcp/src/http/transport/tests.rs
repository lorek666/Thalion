use super::*;
use serde_json::json;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

#[tokio::test]
async fn authentication_rejections_retire_all_http_operations_without_exposing_credentials() {
    let secret = "sk-test-mcp-oauth-t";
    for authenticated in [false, true] {
        for status in [401, 403] {
            for operation in ["POST", "GET", "DELETE"] {
                let server = MockServer::start().await;
                Mock::given(method(operation))
                    .respond_with(ResponseTemplate::new(status).set_body_string(secret))
                    .expect(1)
                    .mount(&server)
                    .await;
                let (snapshot, _) = tokio::sync::watch::channel(DirectorySnapshot::Ready(
                    vec!["office__availability".into()].into(),
                ));
                let endpoint = Url::parse(&format!("{}/mcp", server.uri())).unwrap();
                let adapter = DirectoryHttpClient::new(
                    super::super::safe_builder().build().unwrap(),
                    endpoint.clone(),
                    NonZeroUsize::new(4096).unwrap(),
                    authenticated.then(|| McpSecretToken::new(secret).unwrap()),
                    snapshot.clone(),
                );
                let uri: Arc<str> = endpoint.as_str().into();
                let session: Arc<str> = "account-session".into();
                let error = match operation {
                    "POST" => adapter
                        .post_message(
                            uri,
                            serde_json::from_value(json!({
                                "jsonrpc":"2.0","method":"notifications/initialized"
                            }))
                            .unwrap(),
                            Some(session.clone()),
                            None,
                            Headers::new(),
                        )
                        .await
                        .expect_err("POST must fail closed"),
                    "GET" => adapter
                        .get_stream(uri, Some(session.clone()), None, None, Headers::new())
                        .await
                        .err()
                        .expect("GET must fail closed"),
                    _ => adapter
                        .delete_session(uri, session.clone(), None, Headers::new())
                        .await
                        .expect_err("DELETE must fail closed"),
                };
                assert_eq!(snapshot.borrow().unavailable(), authenticated);
                assert!(!format!("{error:?} {error}").contains(secret));
                let requests = server.received_requests().await.unwrap();
                assert_eq!(requests.len(), 1);
                assert_eq!(
                    requests[0].headers.get(AUTHORIZATION).is_some(),
                    authenticated
                );
            }
        }
    }
}
