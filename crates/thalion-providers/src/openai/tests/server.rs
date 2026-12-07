use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use super::super::{HttpRequest, HttpTransport, ProviderError, ProviderResponse};

#[derive(Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout: Option<Duration>,
}

impl RecordedRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn body_json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }
}

type Handler = dyn Fn(&RecordedRequest) -> Result<ProviderResponse, ProviderError> + Send + Sync;

pub struct MockServer {
    transport: Arc<MockTransport>,
}

struct MockTransport {
    handler: Box<Handler>,
    requests: Mutex<Vec<RecordedRequest>>,
}

impl MockServer {
    pub fn start<F>(handler: F) -> Self
    where
        F: Fn(&RecordedRequest) -> Result<ProviderResponse, ProviderError> + Send + Sync + 'static,
    {
        Self {
            transport: Arc::new(MockTransport {
                handler: Box::new(handler),
                requests: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn uri(&self) -> String {
        "http://mock.invalid".to_owned()
    }

    pub fn transport(&self) -> Arc<dyn HttpTransport> {
        self.transport.clone()
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.transport
            .requests
            .lock()
            .expect("request log lock")
            .clone()
    }
}

#[async_trait]
impl HttpTransport for MockTransport {
    async fn send(&self, request: HttpRequest) -> Result<ProviderResponse, ProviderError> {
        let recorded = RecordedRequest {
            method: request.method.as_str().to_owned(),
            path: request.url.path().to_owned(),
            headers: request.headers,
            body: request.body,
            timeout: request.timeout,
        };
        self.requests
            .lock()
            .expect("request log lock")
            .push(recorded.clone());
        (self.handler)(&recorded)
    }
}
