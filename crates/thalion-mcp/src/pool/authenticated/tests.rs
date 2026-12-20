use std::{collections::BTreeMap, num::NonZeroUsize, sync::Mutex};

use super::*;
use crate::McpCredentialStore;
use serde_json::{Value, json};
use std::{
    io::BufRead,
    process::{Command, Stdio},
};
use tempfile::tempdir;
use thalion_core::store::{McpSecretToken, mcp_account_partition};
use thalion_core::{
    permission::{CallOrigin, DefaultPermissionService, PermissionService, UserAnswer},
    provider::ToolCall,
    tool::{CancelToken, ToolCtx},
};
use thalion_tools::{FileCheckpointStore, InvocationStatus, ToolRegistry};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{method, path},
};

#[tokio::test]
async fn unsafe_dns_never_prefetches_credentials_even_with_a_private_cold_cache_or_account_switch()
{
    use crate::http::{DnsResolver, HttpPeer};
    use std::{
        net::{IpAddr, SocketAddr, TcpListener},
        sync::atomic::{AtomicUsize, Ordering},
    };

    #[derive(Default)]
    struct LoadCounter(AtomicUsize);
    impl McpCredentialStore for LoadCounter {
        fn load(&self, _: &str, _: &str) -> Result<McpSecretToken, McpCredentialError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            McpSecretToken::new("synthetic-mcp-token-value")
        }
        fn save(&self, _: &str, _: &str, _: &McpSecretToken) -> Result<(), McpCredentialError> {
            Ok(())
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), McpCredentialError> {
            Ok(())
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = reqwest::Url::parse(&format!("https://mcp.example.com:{port}/mcp")).unwrap();
    let private: Vec<IpAddr> = [
        "127.0.0.1",
        "::1",
        "10.0.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "fc00::1",
        "::ffff:127.0.0.1",
    ]
    .into_iter()
    .map(|ip| ip.parse().unwrap())
    .collect();
    let mut answers: Vec<Result<Vec<SocketAddr>, ()>> = private
        .into_iter()
        .map(|ip| Ok(vec![SocketAddr::new(ip, port)]))
        .collect();
    answers.extend([
        Ok(vec![
            SocketAddr::new("93.184.216.34".parse().unwrap(), port),
            SocketAddr::new("10.0.0.5".parse().unwrap(), port),
        ]),
        Ok(Vec::new()),
        Err(()),
        Ok(vec![
            SocketAddr::new("93.184.216.34".parse().unwrap(), port);
            17
        ]),
        Ok(vec!["93.184.216.34:0".parse().unwrap()]),
    ]);
    for answer in answers {
        let temporary = tempdir().unwrap();
        let home = std::fs::canonicalize(temporary.path()).unwrap();
        let account = "account-a";
        let partition = mcp_account_partition(account).unwrap();
        let labels = vec!["office__availability".to_owned()];
        McpPrivateDirectoryCache::open_at(&home)
            .unwrap()
            .save("office", &partition, "1", &labels, &labels)
            .unwrap();
        let credentials = Arc::new(LoadCounter::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let resolver: DnsResolver = Arc::new(move |_, _| {
            observed.fetch_add(1, Ordering::Relaxed);
            let answer = answer.clone();
            Box::pin(async move { answer })
        });
        let bound = binding(
            url.as_str().into(),
            account,
            &partition,
            credentials.clone(),
            Some(home),
        );
        // The public constructor validates the same endpoint; inject only DNS,
        // keeping the complete production address and credential policy.
        assert!(DirectoryPool::authenticated_https(bound.clone()).is_some());
        let mut pool =
            AuthenticatedHttpPool::build(bound, HttpPeer::with_resolver(url.clone(), resolver))
                .unwrap();
        assert!(pool.directory().await.is_none());
        assert_eq!(credentials.0.load(Ordering::Relaxed), 0);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        pool.switch_account(
            "account-b".into(),
            mcp_account_partition("account-b").unwrap(),
        )
        .await
        .unwrap();
        assert!(pool.directory().await.is_none());
        assert_eq!(credentials.0.load(Ordering::Relaxed), 0);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

struct PythonFixture(std::process::Child);

const TEST_CA_DER: &[u8] = include_bytes!("../../../tests/fixtures/mcp-test-ca.der");
const TEST_SERVER_DER: &[u8] = include_bytes!("../../../tests/fixtures/mcp-test-server.der");
const TEST_SERVER_KEY_DER: &[u8] =
    include_bytes!("../../../tests/fixtures/mcp-test-server-key.der");

impl Drop for PythonFixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Default)]
struct Credentials(Mutex<BTreeMap<(String, String), McpSecretToken>>);

impl McpCredentialStore for Credentials {
    fn load(&self, server: &str, account: &str) -> Result<McpSecretToken, McpCredentialError> {
        self.0
            .lock()
            .map_err(|_| McpCredentialError::Unavailable)?
            .get(&(server.into(), account.into()))
            .cloned()
            .ok_or(McpCredentialError::Missing)
    }
    fn save(
        &self,
        server: &str,
        account: &str,
        token: &McpSecretToken,
    ) -> Result<(), McpCredentialError> {
        self.0
            .lock()
            .map_err(|_| McpCredentialError::Unavailable)?
            .insert((server.into(), account.into()), token.clone());
        Ok(())
    }
    fn delete(&self, server: &str, account: &str) -> Result<(), McpCredentialError> {
        self.0
            .lock()
            .map_err(|_| McpCredentialError::Unavailable)?
            .remove(&(server.into(), account.into()));
        Ok(())
    }
}

#[tokio::test]
async fn trusted_loopback_https_authenticates_discovery_and_private_account_switch()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = tempdir().unwrap();
    let root = std::fs::canonicalize(temporary.path()).unwrap();
    let certificate = root.join("fixture-cert.der");
    let private_key = root.join("fixture-key.der");
    let ca_certificate = root.join("fixture-ca.der");
    let ca_certificate_pem = root.join("fixture-ca.der.pem");
    std::fs::write(&certificate, TEST_SERVER_DER).unwrap();
    std::fs::write(&private_key, TEST_SERVER_KEY_DER).unwrap();
    std::fs::write(&ca_certificate, TEST_CA_DER).unwrap();
    let seen = root.join("seen.txt");
    let script = root.join("https_fixture.py");
    std::fs::write(&script, r#"
import base64, http.server, json, ssl, sys
def pem(path, label):
    encoded = base64.b64encode(open(path, 'rb').read()).decode('ascii')
    target = path + '.pem'
    with open(target, 'w', encoding='ascii') as output:
        output.write('-----BEGIN ' + label + '-----\n')
        for start in range(0, len(encoded), 64): output.write(encoded[start:start+64] + '\n')
        output.write('-----END ' + label + '-----\n')
    return target
ca_certificate_pem = pem(sys.argv[3], 'CERTIFICATE')
seen = sys.argv[4]
class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_POST(self):
        auth = self.headers.get('Authorization', '')
        marker = {'Bearer sk-test-mcp-oauth-a':'old', 'Bearer sk-test-mcp-oauth-b':'new', 'Bearer sk-test-mcp-oauth-r1':'401', 'Bearer sk-test-mcp-oauth-r3':'403'}.get(auth, 'missing')
        with open(seen, 'a', encoding='utf-8') as output: output.write(marker + chr(10))
        if marker in ('missing', '401', '403'):
            self.send_response(403 if marker == '403' else 401); self.end_headers(); return
        message = json.loads(self.rfile.read(int(self.headers.get('Content-Length', '0'))))
        method = message.get('method')
        if method in ('initialize', 'server/discover'):
            result = {'protocolVersion': message.get('params', {}).get('protocolVersion', '2025-03-26'), 'serverInfo': {'name':'fixture','version':'1'}, 'capabilities': {'tools':{}}}
        elif method == 'notifications/initialized': self.send_response(202); self.end_headers(); return
        elif method == 'tools/list':
            name = 'availability' if marker == 'old' else 'calendar'
            result = {'tools':[{'name':name,'inputSchema':{'type':'object','properties':{},'additionalProperties':False}}]}
        elif method == 'tools/call': result = {'content':[{'type':'text','text':'approved'}]}
        else: self.send_response(400); self.end_headers(); return
        body = json.dumps({'jsonrpc':'2.0','id':message.get('id'),'result':result}).encode()
        self.send_response(200); self.send_header('Content-Type','application/json'); self.send_header('Content-Length',str(len(body))); self.send_header('Connection','close'); self.end_headers(); self.wfile.write(body); self.close_connection = True
server = http.server.HTTPServer(('127.0.0.1', 0), Handler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); context.load_cert_chain(pem(sys.argv[1], 'CERTIFICATE'), pem(sys.argv[2], 'PRIVATE KEY'))
server.socket = context.wrap_socket(server.socket, server_side=True)
print(server.server_address[1], flush=True); server.serve_forever()
"#).unwrap();
    let python = if cfg!(windows) { "python" } else { "python3" };
    let mut child = PythonFixture(
        Command::new(python)
            .args([
                "-u",
                script.to_str().unwrap(),
                certificate.to_str().unwrap(),
                private_key.to_str().unwrap(),
                ca_certificate.to_str().unwrap(),
                seen.to_str().unwrap(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let port: u16 = std::io::BufReader::new(child.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap()
        .parse()
        .unwrap();
    let endpoint = format!("https://127.0.0.1:{port}/mcp");
    let probe = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .add_root_certificate(
            reqwest::Certificate::from_pem(&std::fs::read(&ca_certificate_pem).unwrap()).unwrap(),
        )
        .build()
        .unwrap()
        .post(&endpoint)
        .header("authorization", "Bearer sk-test-mcp-oauth-a")
        .body("{}");
    let response = probe.send().await;
    if let Err(error) = response {
        let mut causes = Vec::new();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            causes.push(cause.to_string());
            source = cause.source();
        }
        return Err(format!("direct reqwest probe failed: {error:?}; causes={causes:?}").into());
    }
    let _ = std::fs::remove_file(&seen);

    let credentials = Arc::new(Credentials::default());
    credentials
        .save(
            "office",
            "account-a",
            &McpSecretToken::new("sk-test-mcp-oauth-a").unwrap(),
        )
        .unwrap();
    credentials
        .save(
            "office",
            "account-b",
            &McpSecretToken::new("sk-test-mcp-oauth-b").unwrap(),
        )
        .unwrap();
    let partition_a = mcp_account_partition("account-a").unwrap();
    let partition_b = mcp_account_partition("account-b").unwrap();
    let cache_home = root.join("profile");
    std::fs::create_dir(&cache_home).unwrap();
    let mut pool = AuthenticatedHttpPool::fixture_https(
        binding(
            endpoint.clone(),
            "account-a",
            &partition_a,
            credentials.clone(),
            Some(cache_home.clone()),
        ),
        std::fs::read(&ca_certificate_pem).unwrap(),
    )
    .unwrap();
    let first_directory = pool.directory().await;
    let received = std::fs::read_to_string(&seen).unwrap_or_default();
    assert_eq!(
        first_directory.as_deref(),
        Some([String::from("office__availability")].as_slice()),
        "requests={received}"
    );

    let workspace = root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let runtime = root.join("runtime");
    let context = ToolCtx {
        session_id: "test-session".into(),
        task_id: "test-task".into(),
        workspace: workspace.clone(),
        workspace_dir: ToolCtx::open_workspace(&workspace).unwrap(),
        checkpoints: Arc::new(FileCheckpointStore::open(&runtime, &workspace).unwrap()),
        cancel: CancelToken::new(),
        ledger: Arc::default(),
    };
    let mut registry = ToolRegistry::at(&runtime);
    let schema = json!({"type":"object","properties":{},"additionalProperties":false});
    pool.register_https_tool(&mut registry, "availability", schema.clone())
        .await
        .unwrap();
    let permission = DefaultPermissionService::new();
    let origin = CallOrigin {
        session_id: &context.session_id,
        task_id: &context.task_id,
        workspace: &workspace,
    };
    let call = ToolCall {
        id: "first".into(),
        name: "office__availability".into(),
        args: json!({}),
        provider_state: None,
    };
    let digest = match registry.invoke(call.clone(), &context, &permission).await {
        InvocationStatus::NeedsApproval {
            approval_digest, ..
        } => approval_digest,
        result => return Err(format!("expected approval, got {result:?}").into()),
    };
    permission.record_answer(&origin, &call.id, &digest, UserAnswer::Approved);
    assert!(matches!(registry.invoke(call, &context, &permission).await,
        InvocationStatus::Completed(result) if !result.is_error && result.content == "approved"));

    assert!(
        pool.switch_account("account-b".into(), partition_b.clone())
            .await
            .is_ok()
    );
    assert!(
        McpPrivateDirectoryCache::open_read_only_at(&cache_home)
            .unwrap()
            .load(
                "office",
                &partition_a,
                "1",
                &["office__availability".into(), "office__calendar".into()]
            )
            .unwrap()
            .is_none()
    );
    let stale = ToolCall {
        id: "stale".into(),
        name: "office__availability".into(),
        args: json!({}),
        provider_state: None,
    };
    let stale_digest = match registry.invoke(stale.clone(), &context, &permission).await {
        InvocationStatus::NeedsApproval {
            approval_digest, ..
        } => approval_digest,
        result => return Err(format!("expected fresh approval, got {result:?}").into()),
    };
    permission.record_answer(&origin, &stale.id, &stale_digest, UserAnswer::Approved);
    assert!(
        matches!(registry.invoke(stale, &context, &permission).await,
        InvocationStatus::Completed(result) if result.is_error)
    );
    let switched = pool.directory().await;
    let requests_on_switch = std::fs::read_to_string(&seen).unwrap_or_default();
    assert_eq!(
        switched.as_deref(),
        Some([String::from("office__calendar")].as_slice()),
        "requests={requests_on_switch}"
    );
    pool.register_https_tool(&mut registry, "calendar", schema)
        .await
        .unwrap();
    let received = std::fs::read_to_string(&seen).unwrap();
    assert!(received.lines().any(|line| line == "old"));
    assert!(
        received
            .lines()
            .skip_while(|line| *line != "new")
            .any(|line| line == "new")
    );
    assert!(
        !received
            .lines()
            .skip_while(|line| *line != "new")
            .skip(1)
            .any(|line| line == "old")
    );
    let requests_before_missing = received.lines().count();
    let missing = AuthenticatedHttpPool::fixture_https(
        binding(
            endpoint.clone(),
            "missing-account",
            &mcp_account_partition("missing-account").unwrap(),
            credentials.clone(),
            None,
        ),
        std::fs::read(&ca_certificate_pem).unwrap(),
    )
    .unwrap();
    assert!(missing.directory().await.is_none());
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap().lines().count(),
        requests_before_missing
    );
    for status in ["401", "403"] {
        let account = format!("rejected-{status}");
        let secret = match status {
            "401" => "sk-test-mcp-oauth-r1",
            _ => "sk-test-mcp-oauth-r3",
        };
        credentials
            .save("office", &account, &McpSecretToken::new(secret).unwrap())
            .unwrap();
        let mut rejected = AuthenticatedHttpPool::fixture_https(
            binding(
                endpoint.clone(),
                &account,
                &mcp_account_partition(&account).unwrap(),
                credentials.clone(),
                None,
            ),
            std::fs::read(&ca_certificate_pem).unwrap(),
        )
        .unwrap();
        assert!(rejected.directory().await.is_none());
        let requests = std::fs::read_to_string(&seen).unwrap();
        assert_eq!(requests.lines().filter(|line| *line == status).count(), 1);
        assert!(rejected.sign_out().await.is_ok());
    }
    assert!(pool.sign_out().await.is_ok());
    assert!(matches!(
        credentials.load("office", "account-b"),
        Err(McpCredentialError::Missing)
    ));
    Ok(())
}

fn binding(
    endpoint: String,
    account: &str,
    partition: &str,
    credentials: Arc<dyn McpCredentialStore>,
    home: Option<std::path::PathBuf>,
) -> AuthenticatedHttpBinding {
    AuthenticatedHttpBinding {
        directory: DirectoryBinding {
            local_id: "office".into(),
            expected_version: "1".into(),
            known_tools: vec!["availability".into(), "calendar".into()],
            page_limit: NonZeroUsize::new(2).unwrap(),
            cursor_bytes: NonZeroUsize::new(128).unwrap(),
            frame_bytes: NonZeroUsize::new(4096).unwrap(),
        },
        endpoint,
        account: account.into(),
        account_partition: partition.into(),
        credentials,
        private_cache_home: home,
    }
}

fn response(request: &Request, token: &str) -> ResponseTemplate {
    let call: Value = serde_json::from_slice(&request.body).unwrap();
    let method = call["method"].as_str().unwrap_or_default();
    if method == "initialize" || method == "server/discover" {
        ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":call["id"],"result":{
            "protocolVersion":call["params"]["protocolVersion"],"serverInfo":{"name":"fixture","version":"1"},"capabilities":{"tools":{}}}}))
    } else if method == "notifications/initialized" {
        ResponseTemplate::new(202)
    } else if method == "tools/list" {
        let name = if token.ends_with("-a") {
            "availability"
        } else {
            "calendar"
        };
        ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":call["id"],"result":{"tools":[{"name":name,"inputSchema":{"type":"object"}}]}}))
    } else {
        ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":call["id"],"result":{"content":[{"type":"text","text":"ok"}]}}))
    }
}

#[tokio::test]
async fn account_switch_and_sign_out_close_old_transport_and_clear_only_its_partition() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(|request: &Request| {
            let authorization = request
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            response(request, authorization)
        })
        .mount(&server)
        .await;
    let temporary = tempdir().unwrap();
    let home = std::fs::canonicalize(temporary.path()).unwrap();
    let credentials = Arc::new(Credentials::default());
    let first = McpSecretToken::new("sk-test-mcp-oauth-a").unwrap();
    let second = McpSecretToken::new("sk-test-mcp-oauth-b").unwrap();
    credentials.save("office", "account-a", &first).unwrap();
    credentials.save("office", "account-b", &second).unwrap();
    let partition_a = mcp_account_partition("account-a").unwrap();
    let partition_b = mcp_account_partition("account-b").unwrap();
    let mut pool = AuthenticatedHttpPool::fixture(binding(
        format!("{}/mcp", server.uri()),
        "account-a",
        &partition_a,
        credentials.clone(),
        Some(home.clone()),
    ))
    .unwrap();

    assert_eq!(
        pool.directory().await.as_deref(),
        Some([String::from("office__availability")].as_slice())
    );
    assert!(
        pool.switch_account("account-b".into(), partition_b.clone())
            .await
            .is_ok()
    );
    assert!(
        McpPrivateDirectoryCache::open_read_only_at(&home)
            .unwrap()
            .load(
                "office",
                &partition_a,
                "1",
                &["office__availability".into(), "office__calendar".into()]
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(
        pool.directory().await.as_deref(),
        Some([String::from("office__calendar")].as_slice())
    );
    assert!(pool.sign_out().await.is_ok());
    assert!(matches!(
        credentials.load("office", "account-b"),
        Err(McpCredentialError::Missing)
    ));
    assert!(
        McpPrivateDirectoryCache::open_read_only_at(&home)
            .unwrap()
            .load(
                "office",
                &partition_b,
                "1",
                &["office__availability".into(), "office__calendar".into()]
            )
            .unwrap()
            .is_none()
    );

    let requests = server.received_requests().await.unwrap();
    assert!(!requests.is_empty());
    assert!(requests.iter().all(|request| {
        request.headers.get("authorization").is_some_and(|header| {
            header == "Bearer sk-test-mcp-oauth-a" || header == "Bearer sk-test-mcp-oauth-b"
        })
    }));
    let old = requests.iter().filter(|request| {
        request
            .headers
            .get("authorization")
            .is_some_and(|v| v == "Bearer sk-test-mcp-oauth-a")
    });
    assert!(old.clone().all(|request| {
        !serde_json::from_slice::<Value>(&request.body).is_ok_and(|body| {
            body["method"] == "tools/list" && body["params"]["name"] == "calendar"
        })
    }));
}

#[tokio::test]
async fn authenticated_cache_survives_worker_close_until_account_cleanup() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(|request: &Request| response(request, "Bearer sk-test-mcp-oauth-a"))
        .mount(&server)
        .await;
    let temporary = tempdir().unwrap();
    let home = std::fs::canonicalize(temporary.path()).unwrap();
    let credentials = Arc::new(Credentials::default());
    credentials
        .save(
            "office",
            "account-a",
            &McpSecretToken::new("sk-test-mcp-oauth-a").unwrap(),
        )
        .unwrap();
    let partition = mcp_account_partition("account-a").unwrap();
    let mut pool = AuthenticatedHttpPool::fixture(binding(
        format!("{}/mcp", server.uri()),
        "account-a",
        &partition,
        credentials.clone(),
        Some(home.clone()),
    ))
    .unwrap();
    assert_eq!(
        pool.directory().await.as_deref(),
        Some([String::from("office__availability")].as_slice())
    );
    assert!(pool.current_pool().unwrap().close("office").await);
    let cache = McpPrivateDirectoryCache::open_read_only_at(&home).unwrap();
    assert_eq!(
        cache
            .load(
                "office",
                &partition,
                "1",
                &["office__availability".into(), "office__calendar".into()]
            )
            .unwrap(),
        Some(vec!["office__availability".into()])
    );
    drop(cache);

    assert!(pool.sign_out().await.is_ok());
    let bytes = std::fs::read(home.join("mcp-private-directory-v1.db")).unwrap();
    assert!(
        !bytes
            .windows(b"office__availability".len())
            .any(|window| window == b"office__availability")
    );
    assert!(matches!(
        credentials.load("office", "account-a"),
        Err(McpCredentialError::Missing)
    ));
}

#[tokio::test]
async fn missing_and_rejected_credentials_never_retry_anonymously() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(|request: &Request| {
            if request.headers.get("authorization").is_some() {
                ResponseTemplate::new(401)
            } else {
                response(request, "")
            }
        })
        .mount(&server)
        .await;
    let credentials = Arc::new(Credentials::default());
    let missing = AuthenticatedHttpPool::fixture(binding(
        format!("{}/mcp", server.uri()),
        "missing",
        &mcp_account_partition("missing").unwrap(),
        credentials.clone(),
        None,
    ))
    .unwrap();
    assert!(missing.directory().await.is_none());
    assert!(server.received_requests().await.unwrap().is_empty());

    credentials
        .save(
            "office",
            "account-a",
            &McpSecretToken::new("sk-test-mcp-oauth-d").unwrap(),
        )
        .unwrap();
    let denied = AuthenticatedHttpPool::fixture(binding(
        format!("{}/mcp", server.uri()),
        "account-a",
        &mcp_account_partition("account-a").unwrap(),
        credentials,
        None,
    ))
    .unwrap();
    assert!(denied.directory().await.is_none());
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests.iter().all(|request| {
        request
            .headers
            .get("authorization")
            .is_some_and(|header| header == "Bearer sk-test-mcp-oauth-d")
    }));
    let error = McpCredentialError::Unavailable.to_string();
    assert!(!error.contains("sk-test-mcp-oauth-d"));
}

#[tokio::test]
async fn private_cold_read_returns_before_refresh_and_never_crosses_account_partitions() {
    let server = MockServer::start().await;
    let reached = Arc::new(tokio::sync::Notify::new());
    let response_signal = reached.clone();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(move |request: &Request| {
            let call: Value = serde_json::from_slice(&request.body).unwrap();
            // The live response differs from account A's saved snapshot.
            let response = response(request, "Bearer sk-test-mcp-oauth-b");
            if call["method"] == "tools/list" {
                response_signal.notify_one();
                response.set_delay(Duration::from_millis(1500))
            } else {
                response
            }
        })
        .mount(&server)
        .await;
    let temporary = tempdir().unwrap();
    let home = std::fs::canonicalize(temporary.path()).unwrap();
    let credentials = Arc::new(Credentials::default());
    for account in ["account-a", "account-b"] {
        credentials
            .save(
                "office",
                account,
                &McpSecretToken::new(format!("sk-test-mcp-oauth-{account}")).unwrap(),
            )
            .unwrap();
    }
    let partition_a = mcp_account_partition("account-a").unwrap();
    let partition_b = mcp_account_partition("account-b").unwrap();
    let allowed = vec!["office__availability".into(), "office__calendar".into()];
    {
        let mut cache = McpPrivateDirectoryCache::open_at(&home).unwrap();
        cache
            .save(
                "office",
                &partition_a,
                "1",
                &allowed,
                &["office__availability".into()],
            )
            .unwrap();
        assert!(
            cache
                .load("office", &partition_b, "1", &allowed)
                .unwrap()
                .is_none()
        );
    }
    let mut account_a = AuthenticatedHttpPool::fixture(binding(
        format!("{}/mcp", server.uri()),
        "account-a",
        &partition_a,
        credentials.clone(),
        Some(home.clone()),
    ))
    .unwrap();
    let mut account_b = AuthenticatedHttpPool::fixture(binding(
        format!("{}/mcp", server.uri()),
        "account-b",
        &partition_b,
        credentials,
        Some(home),
    ))
    .unwrap();
    let cold = tokio::time::timeout(Duration::from_millis(500), account_a.directory())
        .await
        .expect("cold read must not wait for tools/list")
        .unwrap();
    assert_eq!(&*cold, &[String::from("office__availability")]);
    tokio::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), account_b.directory())
            .await
            .is_err(),
        "account B must wait for its own directory instead of reading A's cache"
    );
    let mut updates = account_a
        .current_pool()
        .unwrap()
        .worker("office")
        .unwrap()
        .snapshot
        .subscribe();
    tokio::time::timeout(
        Duration::from_secs(5),
        updates.wait_for(|snapshot| matches!(snapshot, DirectorySnapshot::Ready(_))),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        account_a.directory().await.as_deref(),
        Some([String::from("office__calendar")].as_slice())
    );
    assert_eq!(
        &*cold,
        &[String::from("office__availability")],
        "refresh must not mutate the previously returned Arc snapshot"
    );
    assert!(account_a.sign_out().await.is_ok());
    assert!(account_b.sign_out().await.is_ok());
}

// Hold the selected loopback request until the test observes the preceding
// state. POST responses use Connection: close so the listener GET has its own
// stream regardless of connection reuse or the time spent opening SQLite.
async fn gated_fixture(
    server: &MockServer,
    initial: u8,
) -> (String, watch::Sender<bool>, Arc<tokio::sync::Notify>) {
    use tokio::net::{TcpListener, TcpStream};

    let upstream = server.uri().strip_prefix("http://").unwrap().to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
    let (release, gate) = watch::channel(false);
    let reached = Arc::new(tokio::sync::Notify::new());
    let task_reached = reached.clone();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let upstream = upstream.clone();
            let mut gate = gate.clone();
            let reached = task_reached.clone();
            tokio::spawn(async move {
                let mut first = [0];
                if client.peek(&mut first).await.ok() != Some(1) {
                    return;
                }
                if first[0] == initial {
                    reached.notify_one();
                    if gate.wait_for(|released| *released).await.is_err() {
                        return;
                    }
                }
                let mut mock = TcpStream::connect(upstream).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut mock).await;
            });
        }
    });
    (endpoint, release, reached)
}

#[tokio::test]
async fn authenticated_listener_rejection_invalidates_discovered_tools_without_more_calls()
-> Result<(), Box<dyn std::error::Error>> {
    for status in [401, 403] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(|request: &Request| {
                let call: Value = serde_json::from_slice(&request.body).unwrap();
                let response = response(request, "Bearer sk-test-mcp-oauth-a")
                    .insert_header("connection", "close");
                if call["method"] == "initialize" {
                    response.insert_header("mcp-session-id", "authenticated-listener")
                } else {
                    response
                }
            })
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let credentials = Arc::new(Credentials::default());
        credentials
            .save(
                "office",
                "account-a",
                &McpSecretToken::new("sk-test-mcp-oauth-a").unwrap(),
            )
            .unwrap();
        let cache_dir = tempdir().unwrap();
        let cache_home = std::fs::canonicalize(cache_dir.path()).unwrap();
        let (endpoint, reject, gate_reached) = gated_fixture(&server, b'G').await;
        let pool = AuthenticatedHttpPool::fixture(binding(
            endpoint,
            "account-a",
            &mcp_account_partition("account-a").unwrap(),
            credentials,
            Some(cache_home.clone()),
        ))
        .unwrap();
        assert_eq!(
            pool.directory().await.as_deref(),
            Some(["office__availability".to_owned()].as_slice())
        );
        let temporary = tempdir().unwrap();
        let root = std::fs::canonicalize(temporary.path()).unwrap();
        let workspace = root.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let runtime = root.join("runtime");
        let context = ToolCtx {
            session_id: "listener-session".into(),
            task_id: "listener-task".into(),
            workspace: workspace.clone(),
            workspace_dir: ToolCtx::open_workspace(&workspace).unwrap(),
            checkpoints: Arc::new(FileCheckpointStore::open(&runtime, &workspace).unwrap()),
            cancel: CancelToken::new(),
            ledger: Arc::default(),
        };
        let mut registry = ToolRegistry::at(&runtime);
        pool.register_https_tool(
            &mut registry,
            "availability",
            json!({"type":"object","properties":{},"additionalProperties":false}),
        )
        .await
        .unwrap();
        let mut updates = pool
            .current_pool()
            .unwrap()
            .worker("office")
            .unwrap()
            .snapshot
            .subscribe();
        assert_eq!(
            read_partition(&cache_home, "account-a").unwrap(),
            ["office__availability"]
        );
        tokio::time::timeout(Duration::from_secs(5), gate_reached.notified())
            .await
            .expect("listener GET must reach the test gate before rejection");
        reject.send_replace(true);
        assert!(
            tokio::time::timeout(
                Duration::from_secs(2),
                updates.wait_for(DirectorySnapshot::unavailable)
            )
            .await
            .is_ok(),
            "HTTP {status} listener rejection left the account connected"
        );
        assert!(pool.directory().await.is_none());
        let permission = DefaultPermissionService::new();
        let call = ToolCall {
            id: "retired-listener".into(),
            name: "office__availability".into(),
            args: json!({}),
            provider_state: None,
        };
        let digest = match registry.invoke(call.clone(), &context, &permission).await {
            InvocationStatus::NeedsApproval {
                approval_digest, ..
            } => approval_digest,
            result => return Err(format!("expected approval, got {result:?}").into()),
        };
        permission.record_answer(
            &CallOrigin {
                session_id: &context.session_id,
                task_id: &context.task_id,
                workspace: &workspace,
            },
            &call.id,
            &digest,
            UserAnswer::Approved,
        );
        assert!(
            matches!(registry.invoke(call, &context, &permission).await, InvocationStatus::Completed(result) if result.is_error)
        );
        let requests = server.received_requests().await.unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.method.as_str() == "GET")
                .count(),
            1
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| serde_json::from_slice::<Value>(&request.body)
                    .is_ok_and(|call| call["method"] == "tools/call"))
                .count(),
            0
        );
        assert!(pool.current_pool().unwrap().close("office").await);
        assert!(
            read_partition(&cache_home, "account-a").is_none(),
            "listener HTTP {status} left a stale directory"
        );
    }
    Ok(())
}

fn read_partition(home: &std::path::Path, account: &str) -> Option<Vec<String>> {
    McpPrivateDirectoryCache::open_read_only_at(home)
        .unwrap()
        .load(
            "office",
            &mcp_account_partition(account).unwrap(),
            "1",
            &["office__availability".into(), "office__calendar".into()],
        )
        .unwrap()
}

fn cached_binding(server: &MockServer, home: &std::path::Path) -> AuthenticatedHttpBinding {
    let credentials = Arc::new(Credentials::default());
    let mut cache = McpPrivateDirectoryCache::open_at(home).unwrap();
    for account in ["account-a", "account-b"] {
        credentials
            .save(
                "office",
                account,
                &McpSecretToken::new(format!("sk-test-{account}")).unwrap(),
            )
            .unwrap();
        let labels = ["office__calendar".into()];
        cache
            .save(
                "office",
                &mcp_account_partition(account).unwrap(),
                "1",
                &labels,
                &labels,
            )
            .unwrap();
    }
    binding(
        format!("{}/mcp", server.uri()),
        "account-a",
        &mcp_account_partition("account-a").unwrap(),
        credentials,
        Some(home.to_owned()),
    )
}

#[tokio::test]
async fn ready_directory_wins_over_an_older_disk_snapshot() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|req: &Request| response(req, "test-a"))
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let home = std::fs::canonicalize(temp.path()).unwrap();
    let binding = cached_binding(&server, &home);
    let pool = AuthenticatedHttpPool::fixture(binding.clone()).unwrap();
    let ready = pool
        .current_pool()
        .unwrap()
        .directory("office")
        .await
        .unwrap();
    assert_eq!(&*ready, &["office__availability"]);
    let _ = cached_binding(&server, &home);
    assert_eq!(
        read_partition(&home, "account-a").unwrap(),
        ["office__calendar"]
    );
    assert_eq!(pool.directory().await.as_deref(), Some(&*ready));
    binding.credentials.delete("office", "account-a").unwrap();
    assert!(pool.directory().await.is_none());
    assert!(pool.current_pool().unwrap().close("office").await);
}

#[tokio::test]
async fn retiring_a_cold_refresh_cannot_repopulate_the_old_partition() {
    for logout in [false, true] {
        let server = MockServer::start().await;
        let seen = Arc::new(tokio::sync::Notify::new());
        let reached = seen.clone();
        Mock::given(method("POST"))
            .respond_with(move |req: &Request| {
                let reply = response(req, "test-a");
                if serde_json::from_slice::<Value>(&req.body).unwrap()["method"] == "tools/list" {
                    reached.notify_one();
                    return reply.set_delay(Duration::from_millis(400));
                }
                reply
            })
            .mount(&server)
            .await;
        let temp = tempdir().unwrap();
        let home = std::fs::canonicalize(temp.path()).unwrap();
        let mut pool = AuthenticatedHttpPool::fixture(cached_binding(&server, &home)).unwrap();
        let old = pool.current_pool().unwrap();
        let cold = pool.directory().await.unwrap();
        assert_eq!(&*cold, &["office__calendar"]);
        timeout(Duration::from_secs(5), seen.notified())
            .await
            .unwrap();
        if logout {
            pool.sign_out().await.unwrap();
        } else {
            pool.switch_account(
                "account-b".into(),
                mcp_account_partition("account-b").unwrap(),
            )
            .await
            .unwrap();
        }
        assert!(old.directory("office").await.is_none());
        assert!(old.close("office").await);
        assert_eq!(read_partition(&home, "account-a"), None);
        assert_eq!(
            read_partition(&home, "account-b").unwrap(),
            ["office__calendar"]
        );
    }
}

#[tokio::test]
async fn cold_refresh_rejection_clears_only_the_rejected_partition() {
    for status in [401, 403] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let temp = tempdir().unwrap();
        let home = std::fs::canonicalize(temp.path()).unwrap();
        let mut binding = cached_binding(&server, &home);
        let (endpoint, reject, gate_reached) = gated_fixture(&server, b'P').await;
        binding.endpoint = endpoint;
        let pool = AuthenticatedHttpPool::fixture(binding.clone()).unwrap();
        assert_eq!(&*pool.directory().await.unwrap(), &["office__calendar"]);
        tokio::time::timeout(Duration::from_secs(5), gate_reached.notified())
            .await
            .expect("cold refresh must reach the test gate before rejection");
        reject.send_replace(true);
        let mut done = pool
            .current_pool()
            .unwrap()
            .worker("office")
            .unwrap()
            .finished
            .clone();
        timeout(Duration::from_secs(5), done.wait_for(Option::is_some))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(read_partition(&home, "account-a"), None);
        assert_eq!(
            read_partition(&home, "account-b").unwrap(),
            ["office__calendar"]
        );
        let reopened = AuthenticatedHttpPool::fixture(binding).unwrap();
        assert!(reopened.directory().await.is_none());
        assert!(reopened.current_pool().unwrap().close("office").await);
    }
}

#[tokio::test]
async fn approved_call_rejection_discards_the_live_account_cache()
-> Result<(), Box<dyn std::error::Error>> {
    for status in [401, 403] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                let message: Value = serde_json::from_slice(&request.body).unwrap();
                if message["method"] == "tools/call" {
                    return ResponseTemplate::new(status);
                }
                response(request, "test-a")
            })
            .mount(&server)
            .await;
        let temp = tempdir()?;
        let home = std::fs::canonicalize(temp.path())?;
        let pool = AuthenticatedHttpPool::fixture(cached_binding(&server, &home)).unwrap();
        let runtime = home.join("runtime");
        let workspace = home.join("workspace");
        std::fs::create_dir(&workspace)?;
        let context = ToolCtx {
            session_id: "call-session".into(),
            task_id: "call-task".into(),
            workspace: workspace.clone(),
            workspace_dir: ToolCtx::open_workspace(&workspace).unwrap(),
            checkpoints: Arc::new(FileCheckpointStore::open(&runtime, &workspace).unwrap()),
            cancel: CancelToken::new(),
            ledger: Arc::default(),
        };
        let mut registry = ToolRegistry::at(&runtime);
        pool.register_https_tool(
            &mut registry,
            "availability",
            json!({"type":"object","properties":{},"additionalProperties":false}),
        )
        .await?;
        assert_eq!(
            read_partition(&home, "account-a").unwrap(),
            ["office__availability"]
        );
        let permission = DefaultPermissionService::new();
        let call = ToolCall {
            id: "approved".into(),
            name: "office__availability".into(),
            args: json!({}),
            provider_state: None,
        };
        let digest = match registry.invoke(call.clone(), &context, &permission).await {
            InvocationStatus::NeedsApproval {
                approval_digest, ..
            } => approval_digest,
            result => return Err(format!("expected approval, got {result:?}").into()),
        };
        permission.record_answer(
            &CallOrigin {
                session_id: &context.session_id,
                task_id: &context.task_id,
                workspace: &workspace,
            },
            &call.id,
            &digest,
            UserAnswer::Approved,
        );
        assert!(matches!(registry.invoke(call, &context, &permission).await,
            InvocationStatus::Completed(result) if result.is_error));
        assert!(pool.directory().await.is_none());
        assert_eq!(read_partition(&home, "account-a"), None);
        assert_eq!(
            read_partition(&home, "account-b").unwrap(),
            ["office__calendar"]
        );
        assert_eq!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|req| serde_json::from_slice::<Value>(&req.body)
                    .is_ok_and(|msg| msg["method"] == "tools/call"))
                .count(),
            1
        );
    }
    Ok(())
}

#[tokio::test]
async fn ordinary_close_during_refresh_keeps_the_prior_snapshot() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(3)))
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let home = std::fs::canonicalize(temp.path()).unwrap();
    let pool = AuthenticatedHttpPool::fixture(cached_binding(&server, &home)).unwrap();
    assert_eq!(&*pool.directory().await.unwrap(), &["office__calendar"]);
    assert!(pool.current_pool().unwrap().close("office").await);
    assert_eq!(
        read_partition(&home, "account-a").unwrap(),
        ["office__calendar"]
    );
}

#[tokio::test]
async fn refresh_and_cache_read_reject_unsafe_dns_before_credentials() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct LoadCounter(AtomicUsize);
    impl McpCredentialStore for LoadCounter {
        fn load(&self, _: &str, _: &str) -> Result<McpSecretToken, McpCredentialError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            McpSecretToken::new("fixture-token")
        }
        fn save(&self, _: &str, _: &str, _: &McpSecretToken) -> Result<(), McpCredentialError> {
            Ok(())
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), McpCredentialError> {
            Ok(())
        }
    }
    let credentials = Arc::new(LoadCounter(AtomicUsize::new(0)));
    let resolver: crate::http::DnsResolver =
        Arc::new(|_, _| Box::pin(async { Ok(vec!["127.0.0.1:443".parse().unwrap()]) }));
    let url = reqwest::Url::parse("https://fixture.example/mcp").unwrap();
    let pool = AuthenticatedHttpPool::build(
        binding(
            url.to_string(),
            "fixture-account",
            &mcp_account_partition("fixture-account").unwrap(),
            credentials.clone(),
            None,
        ),
        HttpPeer::with_resolver(url, resolver),
    )
    .unwrap();
    let started = AtomicBool::new(false);
    assert!(
        pool.refresh_directory(|| {
            started.store(true, Ordering::Relaxed);
        })
        .await
        .is_none()
    );
    assert!(
        !started.load(Ordering::Relaxed),
        "rejected DNS must not start discovery"
    );
    assert!(pool.cached_private_directory().await.is_none());
    assert_eq!(credentials.0.load(Ordering::Relaxed), 0);
    assert!(pool.close().await);
}

#[tokio::test]
async fn refresh_requires_a_successful_write_even_when_old_cache_matches_live_labels() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(|request: &Request| response(request, "fixture-a"))
        .mount(&server)
        .await;
    let temp = tempdir().unwrap();
    let home = std::fs::canonicalize(temp.path()).unwrap();
    let partition = mcp_account_partition("fixture-account").unwrap();
    let labels = vec!["office__availability".to_string()];
    McpPrivateDirectoryCache::open_at(&home)
        .unwrap()
        .save("office", &partition, "1", &labels, &labels)
        .unwrap();
    let credentials = Arc::new(Credentials::default());
    credentials
        .save(
            "office",
            "fixture-account",
            &McpSecretToken::new("fixture-token").unwrap(),
        )
        .unwrap();
    let pool = AuthenticatedHttpPool::fixture(binding(
        format!("{}/mcp", server.uri()),
        "fixture-account",
        &partition,
        credentials,
        Some(home),
    ))
    .unwrap();
    // A deterministic storage failure: live discovery and read-only cache access stay real.
    Arc::get_mut(&mut pool.pool.lock().unwrap())
        .unwrap()
        .persist = Some(Arc::new(|_, _| false));
    assert!(pool.refresh_directory(|| {}).await.is_none());
    assert_eq!(
        pool.cached_private_directory().await.unwrap().as_ref(),
        labels
    );
    assert_eq!(pool.directory().await.unwrap().as_ref(), labels);
    assert!(pool.close().await);
}
