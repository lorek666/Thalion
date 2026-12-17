use std::{
    collections::HashMap,
    num::NonZeroUsize,
    sync::{Arc, Condvar, Mutex, mpsc},
    time::Duration,
};

use super::{Connection, McpRuntime, McpRuntimeError};
use crate::{
    AuthenticatedHttpBinding, DirectoryBinding, DirectoryPool, HttpDirectoryBinding,
    McpCredentialError, McpCredentialStore, McpSecretToken,
    http::{HttpPeer, create_pool},
};
use serde_json::{Value, json};
use thalion_core::{
    permission::{CallOrigin, DefaultPermissionService, PermissionService, UserAnswer},
    provider::ToolCall,
    store::{McpPrivateDirectoryCache, mcp_account_partition},
    tool::{CancelToken, ToolCtx},
};
use thalion_tools::{FileCheckpointStore, InvocationStatus, ToolRegistry};
use tokio::sync::Mutex as AsyncMutex;
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{method, path},
};

struct TestCredentials;

#[derive(Default)]
struct MemoryCredentials(Mutex<HashMap<(String, String), String>>);

impl MemoryCredentials {
    fn save_token(&self, service: &str, account: &str, value: &str) {
        self.0
            .lock()
            .unwrap()
            .insert((service.into(), account.into()), value.into());
    }

    fn contains(&self, service: &str, account: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .contains_key(&(service.into(), account.into()))
    }
}

impl McpCredentialStore for MemoryCredentials {
    fn load(&self, service: &str, account: &str) -> Result<McpSecretToken, McpCredentialError> {
        let value = self
            .0
            .lock()
            .unwrap()
            .get(&(service.into(), account.into()))
            .cloned()
            .ok_or(McpCredentialError::Missing)?;
        McpSecretToken::new(value)
    }

    fn save(
        &self,
        service: &str,
        account: &str,
        token: &McpSecretToken,
    ) -> Result<(), McpCredentialError> {
        self.save_token(service, account, token.expose());
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), McpCredentialError> {
        self.0
            .lock()
            .unwrap()
            .remove(&(service.into(), account.into()));
        Ok(())
    }
}

impl McpCredentialStore for TestCredentials {
    fn load(&self, _: &str, _: &str) -> Result<McpSecretToken, McpCredentialError> {
        McpSecretToken::new("synthetic-mcp-runtime-token-a")
    }

    fn save(&self, _: &str, _: &str, _: &McpSecretToken) -> Result<(), McpCredentialError> {
        Ok(())
    }

    fn delete(&self, _: &str, _: &str) -> Result<(), McpCredentialError> {
        Ok(())
    }
}

struct BlockingDeleteCredentials {
    started: mpsc::Sender<()>,
    gate: Arc<(Mutex<bool>, Condvar)>,
}

struct ReleaseDeleteGateOnDrop(Arc<(Mutex<bool>, Condvar)>);

impl Drop for ReleaseDeleteGateOnDrop {
    fn drop(&mut self) {
        let (released, wake) = &*self.0;
        if let Ok(mut released) = released.lock() {
            *released = true;
            wake.notify_all();
        }
    }
}

impl McpCredentialStore for BlockingDeleteCredentials {
    fn load(&self, _: &str, _: &str) -> Result<McpSecretToken, McpCredentialError> {
        McpSecretToken::new("synthetic-mcp-runtime-token-b")
    }

    fn save(&self, _: &str, _: &str, _: &McpSecretToken) -> Result<(), McpCredentialError> {
        Ok(())
    }

    fn delete(&self, _: &str, _: &str) -> Result<(), McpCredentialError> {
        self.started
            .send(())
            .map_err(|_| McpCredentialError::Unavailable)?;
        let (released, wake) = &*self.gate;
        let mut released = released
            .lock()
            .map_err(|_| McpCredentialError::Unavailable)?;
        while !*released {
            released = wake
                .wait(released)
                .map_err(|_| McpCredentialError::Unavailable)?;
        }
        Ok(())
    }
}

fn directory(local_id: &str) -> DirectoryBinding {
    DirectoryBinding {
        local_id: local_id.into(),
        expected_version: "1".into(),
        known_tools: vec!["availability".into()],
        page_limit: NonZeroUsize::new(2).unwrap(),
        cursor_bytes: NonZeroUsize::new(128).unwrap(),
        frame_bytes: NonZeroUsize::new(4096).unwrap(),
    }
}

fn public(local_id: &str, endpoint: &str) -> HttpDirectoryBinding {
    HttpDirectoryBinding {
        directory: directory(local_id),
        endpoint: endpoint.into(),
    }
}

fn authenticated(local_id: &str, endpoint: &str) -> AuthenticatedHttpBinding {
    let account = "synthetic-account-a".to_owned();
    AuthenticatedHttpBinding {
        directory: directory(local_id),
        endpoint: endpoint.into(),
        account_partition: crate::mcp_account_partition(&account).unwrap(),
        account,
        credentials: Arc::new(TestCredentials),
        private_cache_home: None,
    }
}

fn fixture_binding(local_id: &str) -> DirectoryBinding {
    DirectoryBinding {
        local_id: local_id.into(),
        expected_version: "1".into(),
        known_tools: vec!["availability".into()],
        page_limit: NonZeroUsize::new(2).unwrap(),
        cursor_bytes: NonZeroUsize::new(128).unwrap(),
        frame_bytes: NonZeroUsize::new(4096).unwrap(),
    }
}

fn fixture_runtime(server: Arc<MockServer>, id: &str) -> McpRuntime {
    let runtime = McpRuntime::default();
    insert_public_fixture(&runtime, server, id);
    runtime
}

fn insert_public_fixture(runtime: &McpRuntime, server: Arc<MockServer>, id: &str) {
    let binding = fixture_binding(id);
    let endpoint = format!("{}/mcp", server.uri());
    let factory_server = server.clone();
    let factory_id = id.to_owned();
    let reopen: Arc<dyn Fn() -> Option<DirectoryPool> + Send + Sync> = Arc::new(move || {
        let peer = HttpPeer::fixture(&format!("{}/mcp", factory_server.uri()), false, None)?;
        create_pool(vec![(fixture_binding(&factory_id), peer)], None)
            .and_then(|pool| pool.with_https_call_timeout(Duration::from_secs(30)))
    });
    let peer = HttpPeer::fixture(&endpoint, false, None).unwrap();
    let pool = create_pool(vec![(binding, peer)], None)
        .and_then(|pool| pool.with_https_call_timeout(Duration::from_secs(30)))
        .unwrap();
    runtime.services.lock().unwrap().insert(
        id.into(),
        Arc::new(AsyncMutex::new(Some(Connection::Public { pool, reopen }))),
    );
}

fn response(request: &Request) -> ResponseTemplate {
    let call: Value = serde_json::from_slice(&request.body).unwrap();
    match call["method"].as_str() {
        Some("initialize" | "server/discover") => ResponseTemplate::new(200).set_body_json(
            json!({"jsonrpc":"2.0","id":call["id"],"result":{
                "protocolVersion":call["params"]["protocolVersion"],
                "serverInfo":{"name":"runtime-fixture","version":"1"},
                "capabilities":{"tools":{}}}}),
        ),
        Some("notifications/initialized") => ResponseTemplate::new(202),
        Some("tools/list") => ResponseTemplate::new(200)
            .set_body_json(json!({"jsonrpc":"2.0","id":call["id"],"result":{"tools":[{
                "name":"availability","inputSchema":{"type":"object","properties":{}}}]}})),
        Some("tools/call") => ResponseTemplate::new(200).set_body_json(
            json!({"jsonrpc":"2.0","id":call["id"],"result":{"content":[{
                "type":"text","text":"fixture-ok"}]}}),
        ),
        _ => ResponseTemplate::new(400),
    }
}

fn named_requests(requests: &[Request], name: &str) -> usize {
    requests
        .iter()
        .filter(|request| {
            serde_json::from_slice::<Value>(&request.body)
                .is_ok_and(|value| value["method"] == name)
        })
        .count()
}

fn authenticated_response(request: &Request) -> ResponseTemplate {
    let call: Value = serde_json::from_slice(&request.body).unwrap();
    let token = request
        .headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    match call["method"].as_str() {
        Some("initialize" | "server/discover") => ResponseTemplate::new(200).set_body_json(
            json!({"jsonrpc":"2.0","id":call["id"],"result":{
                "protocolVersion":call["params"]["protocolVersion"],
                "serverInfo":{"name":"runtime-fixture","version":"1"},
                "capabilities":{"tools":{}}}}),
        ),
        Some("notifications/initialized") => ResponseTemplate::new(202),
        Some("tools/list") => {
            let name = if token.ends_with("-a") {
                "availability"
            } else {
                "calendar"
            };
            ResponseTemplate::new(200)
                .set_body_json(json!({"jsonrpc":"2.0","id":call["id"],"result":{"tools":[{
                    "name":name,"inputSchema":{"type":"object","properties":{}}}]}}))
        }
        _ => ResponseTemplate::new(400),
    }
}

fn authenticated_fixture_binding(
    local_id: &str,
    endpoint: String,
    account: &str,
    credentials: Arc<dyn McpCredentialStore>,
    private_cache_home: &std::path::Path,
) -> AuthenticatedHttpBinding {
    AuthenticatedHttpBinding {
        directory: DirectoryBinding {
            local_id: local_id.into(),
            expected_version: "1".into(),
            known_tools: vec!["availability".into(), "calendar".into()],
            page_limit: NonZeroUsize::new(2).unwrap(),
            cursor_bytes: NonZeroUsize::new(128).unwrap(),
            frame_bytes: NonZeroUsize::new(4096).unwrap(),
        },
        endpoint,
        account: account.into(),
        account_partition: mcp_account_partition(account).unwrap(),
        credentials,
        private_cache_home: Some(private_cache_home.to_path_buf()),
    }
}

fn insert_authenticated_fixture(runtime: &McpRuntime, binding: AuthenticatedHttpBinding) {
    let id = binding.directory.local_id.clone();
    let pool = crate::AuthenticatedHttpPool::fixture(binding).unwrap();
    runtime.services.lock().unwrap().insert(
        id,
        Arc::new(AsyncMutex::new(Some(Connection::Authenticated(pool)))),
    );
}

fn save_private_directory(
    home: &std::path::Path,
    service: &str,
    partition: &str,
    names: &[String],
) {
    McpPrivateDirectoryCache::open_at(home)
        .unwrap()
        .save(service, partition, "1", names, names)
        .unwrap();
}

fn read_private_directory(
    home: &std::path::Path,
    service: &str,
    partition: &str,
    allowed: &[String],
) -> Option<Vec<String>> {
    McpPrivateDirectoryCache::open_read_only_at(home)
        .unwrap()
        .load(service, partition, "1", allowed)
        .unwrap()
}

#[tokio::test]
async fn rejects_invalid_public_and_authenticated_bindings() {
    let runtime = McpRuntime::default();
    for binding in [
        public("plain", "http://example.com/mcp"),
        public("loopback", "https://127.0.0.1/mcp"),
        public("local", "https://localhost/mcp"),
        public("bad/id", "https://example.com/mcp"),
    ] {
        assert_eq!(
            runtime.register_public_https(binding).await,
            Err(McpRuntimeError::InvalidBinding)
        );
    }

    let mut invalid_account = authenticated("account", "https://example.com/mcp");
    invalid_account.account_partition = "wrong-partition".into();
    assert_eq!(
        runtime.register_authenticated_https(invalid_account).await,
        Err(McpRuntimeError::InvalidBinding)
    );

    let mut relative_cache = authenticated("relative", "https://example.com/mcp");
    relative_cache.private_cache_home = Some("relative/cache".into());
    assert_eq!(
        runtime.register_authenticated_https(relative_cache).await,
        Err(McpRuntimeError::InvalidBinding)
    );
}

#[tokio::test]
async fn registration_is_unique_sorted_and_debug_never_exposes_bindings() {
    let runtime = McpRuntime::default();
    runtime
        .register_public_https(public("zeta", "https://example.com/zeta"))
        .await
        .unwrap();
    runtime
        .register_public_https(public("alpha", "https://example.com/alpha"))
        .await
        .unwrap();
    assert_eq!(
        runtime
            .register_public_https(public("alpha", "https://example.com/other"))
            .await,
        Err(McpRuntimeError::AlreadyRegistered)
    );
    runtime
        .register_authenticated_https(authenticated(
            "private",
            "https://account-name.example.com/private",
        ))
        .await
        .unwrap();

    assert_eq!(
        runtime.service_ids().await,
        vec!["alpha", "private", "zeta"]
    );
    assert!(runtime.contains("alpha").await);
    let debug = format!("{runtime:?}");
    for hidden in [
        "account-name",
        "synthetic-account-a",
        "synthetic-mcp-runtime-token-a",
        "https://",
    ] {
        assert!(!debug.contains(hidden));
    }
}

#[tokio::test]
async fn account_operations_report_authentication_and_lookup_errors() {
    let runtime = McpRuntime::default();
    runtime
        .register_public_https(public("public", "https://example.com/mcp"))
        .await
        .unwrap();
    assert_eq!(
        runtime
            .switch_account("public", "account-b".into(), "partition-b".into())
            .await,
        Err(McpRuntimeError::NotAuthenticated)
    );
    assert_eq!(
        runtime
            .switch_account("missing", "account-b".into(), "partition-b".into())
            .await,
        Err(McpRuntimeError::NotFound)
    );
    assert_eq!(
        runtime.revoke("missing").await,
        Err(McpRuntimeError::NotFound)
    );
}

#[tokio::test]
async fn shutdown_is_idempotent_and_rejects_new_operations() {
    let home = tempfile::tempdir().unwrap();
    let runtime = McpRuntime::default();
    runtime
        .register_public_https(public("public", "https://example.com/mcp"))
        .await
        .unwrap();
    let (first, second) = tokio::join!(runtime.shutdown(), runtime.shutdown());
    assert_eq!(first, Ok(()));
    assert_eq!(second, Ok(()));
    assert_eq!(runtime.service_ids().await, Vec::<String>::new());
    assert!(!runtime.contains("public").await);
    assert!(runtime.directory("public").await.is_none());
    assert_eq!(
        runtime
            .register_public_https(public("new", "https://example.net/mcp"))
            .await,
        Err(McpRuntimeError::Closed)
    );
    assert_eq!(
        runtime
            .register_authenticated_https(authenticated("new-auth", "https://example.net/mcp"))
            .await,
        Err(McpRuntimeError::Closed)
    );
    assert_eq!(
        runtime.disconnect("public").await,
        Err(McpRuntimeError::Closed)
    );
    assert_eq!(
        runtime
            .switch_account("public", "account-b".into(), "partition-b".into())
            .await,
        Err(McpRuntimeError::Closed)
    );
    assert_eq!(
        runtime
            .register_tool(
                &mut thalion_tools::ToolRegistry::at(home.path()),
                "public",
                "availability",
                serde_json::json!({"type":"object"}),
            )
            .await,
        Err("mcp_unavailable".into())
    );
}

#[tokio::test]
async fn discovered_tools_keep_permission_boundary_and_disconnect_retires_old_tools() {
    let server = Arc::new(MockServer::start().await);
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(response)
        .mount(server.as_ref())
        .await;
    let runtime = fixture_runtime(server.clone(), "office");
    assert_eq!(
        runtime.directory("office").await.as_deref(),
        Some([String::from("office__availability")].as_slice())
    );

    let temporary = tempfile::tempdir().unwrap();
    let workspace = temporary.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let home = temporary.path().join("runtime");
    let context = ToolCtx {
        session_id: "runtime-session".into(),
        task_id: "runtime-task".into(),
        workspace_dir: ToolCtx::open_workspace(&workspace).unwrap(),
        checkpoints: Arc::new(FileCheckpointStore::open(&home, &workspace).unwrap()),
        workspace: workspace.clone(),
        cancel: CancelToken::new(),
        ledger: Arc::default(),
    };
    let mut registry = ToolRegistry::at(&home);
    runtime
        .register_tool(
            &mut registry,
            "office",
            "availability",
            json!({
                "type":"object",
                "properties":{"query":{"type":"string"}},
                "required":["query"],
                "additionalProperties":false
            }),
        )
        .await
        .unwrap();
    let permission = DefaultPermissionService::new();
    let origin = CallOrigin {
        session_id: &context.session_id,
        task_id: &context.task_id,
        workspace: &workspace,
    };
    let denied = ToolCall {
        id: "denied".into(),
        name: "office__availability".into(),
        args: json!({"query":"denied"}),
        provider_state: None,
    };
    let digest = match registry.invoke(denied.clone(), &context, &permission).await {
        InvocationStatus::NeedsApproval {
            approval_digest, ..
        } => approval_digest,
        _ => String::new(),
    };
    assert!(!digest.is_empty(), "the tool call must request approval");
    permission.record_answer(&origin, &denied.id, &digest, UserAnswer::Refused);
    assert!(matches!(
        registry.invoke(denied, &context, &permission).await,
        InvocationStatus::Denied(_)
    ));
    assert_eq!(
        named_requests(&server.received_requests().await.unwrap(), "tools/call"),
        0,
        "connection registration must not approve tool calls"
    );

    let approved = ToolCall {
        id: "approved".into(),
        name: "office__availability".into(),
        args: json!({"query":"approved"}),
        provider_state: None,
    };
    let digest = match registry
        .invoke(approved.clone(), &context, &permission)
        .await
    {
        InvocationStatus::NeedsApproval {
            approval_digest, ..
        } => approval_digest,
        _ => String::new(),
    };
    assert!(!digest.is_empty(), "a distinct call must request approval");
    permission.record_answer(&origin, &approved.id, &digest, UserAnswer::Approved);
    assert!(matches!(
        registry.invoke(approved, &context, &permission).await,
        InvocationStatus::Completed(result) if !result.is_error && result.content == "fixture-ok"
    ));
    let count_before_disconnect = server.received_requests().await.unwrap().len();
    runtime.disconnect("office").await.unwrap();

    let stale = ToolCall {
        id: "stale".into(),
        name: "office__availability".into(),
        args: json!({"query":"stale"}),
        provider_state: None,
    };
    let digest = match registry.invoke(stale.clone(), &context, &permission).await {
        InvocationStatus::NeedsApproval {
            approval_digest, ..
        } => approval_digest,
        _ => String::new(),
    };
    assert!(!digest.is_empty(), "the stale tool still requests approval");
    permission.record_answer(&origin, &stale.id, &digest, UserAnswer::Approved);
    assert!(matches!(
        registry.invoke(stale, &context, &permission).await,
        InvocationStatus::Completed(result) if result.is_error
    ));
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        count_before_disconnect,
        "the retired tool must not send another request"
    );
    assert!(runtime.directory("office").await.is_some());
    assert!(server.received_requests().await.unwrap().len() > count_before_disconnect);

    let mut current_registry = ToolRegistry::at(&home);
    runtime
        .register_tool(
            &mut current_registry,
            "office",
            "availability",
            json!({
                "type":"object",
                "properties":{"query":{"type":"string"}},
                "required":["query"],
                "additionalProperties":false
            }),
        )
        .await
        .unwrap();
    let request_count_before_shutdown =
        named_requests(&server.received_requests().await.unwrap(), "tools/call");
    runtime.shutdown().await.unwrap();
    let after_shutdown = ToolCall {
        id: "after-shutdown".into(),
        name: "office__availability".into(),
        args: json!({"query":"after shutdown"}),
        provider_state: None,
    };
    let digest = match current_registry
        .invoke(after_shutdown.clone(), &context, &permission)
        .await
    {
        InvocationStatus::NeedsApproval {
            approval_digest, ..
        } => approval_digest,
        _ => String::new(),
    };
    assert!(
        !digest.is_empty(),
        "registered tools still require approval"
    );
    permission.record_answer(&origin, &after_shutdown.id, &digest, UserAnswer::Approved);
    assert!(matches!(
        current_registry
            .invoke(after_shutdown, &context, &permission)
            .await,
        InvocationStatus::Completed(result) if result.is_error
    ));
    assert_eq!(
        named_requests(&server.received_requests().await.unwrap(), "tools/call"),
        request_count_before_shutdown,
        "shutdown must make registered tool handles fail without another request"
    );
}

#[tokio::test]
async fn account_switch_and_revoke_only_clear_the_bound_partition_and_credential() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(authenticated_response)
        .mount(&server)
        .await;
    let temporary = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(temporary.path()).unwrap();
    let credentials = Arc::new(MemoryCredentials::default());
    credentials.save_token(
        "calendar",
        "synthetic-account-a",
        "synthetic-mcp-runtime-token-a",
    );
    credentials.save_token(
        "calendar",
        "synthetic-account-b",
        "synthetic-mcp-runtime-token-b",
    );
    credentials.save_token(
        "other",
        "synthetic-account-c",
        "synthetic-mcp-runtime-token-b",
    );
    let partition_a = mcp_account_partition("synthetic-account-a").unwrap();
    let partition_b = mcp_account_partition("synthetic-account-b").unwrap();
    let partition_c = mcp_account_partition("synthetic-account-c").unwrap();
    let names_a = vec!["calendar__availability".to_owned()];
    let names_b = vec!["calendar__calendar".to_owned()];
    let names_c = vec!["other__availability".to_owned()];
    save_private_directory(&home, "calendar", &partition_b, &names_b);
    save_private_directory(&home, "other", &partition_c, &names_c);

    let runtime = McpRuntime::default();
    insert_authenticated_fixture(
        &runtime,
        authenticated_fixture_binding(
            "calendar",
            format!("{}/mcp", server.uri()),
            "synthetic-account-a",
            credentials.clone(),
            &home,
        ),
    );
    assert_eq!(
        runtime.directory("calendar").await.as_deref(),
        Some(names_a.as_slice())
    );
    assert_eq!(
        read_private_directory(&home, "calendar", &partition_a, &names_a),
        Some(names_a)
    );

    let workspace = temporary.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let tool_home = temporary.path().join("tool-home");
    let context = ToolCtx {
        session_id: "runtime-session".into(),
        task_id: "runtime-switch-task".into(),
        workspace_dir: ToolCtx::open_workspace(&workspace).unwrap(),
        checkpoints: Arc::new(FileCheckpointStore::open(&tool_home, &workspace).unwrap()),
        workspace: workspace.clone(),
        cancel: CancelToken::new(),
        ledger: Arc::default(),
    };
    let mut registry = ToolRegistry::at(&tool_home);
    runtime
        .register_tool(
            &mut registry,
            "calendar",
            "availability",
            json!({"type":"object","properties":{},"additionalProperties":false}),
        )
        .await
        .unwrap();

    runtime
        .switch_account(
            "calendar",
            "synthetic-account-b".into(),
            partition_b.clone(),
        )
        .await
        .unwrap();
    assert!(
        read_private_directory(
            &home,
            "calendar",
            &partition_a,
            &["calendar__availability".into(), "calendar__calendar".into()]
        )
        .is_none()
    );
    assert_eq!(
        read_private_directory(&home, "calendar", &partition_b, &names_b),
        Some(names_b.clone())
    );
    assert_eq!(
        read_private_directory(&home, "other", &partition_c, &names_c),
        Some(names_c.clone())
    );
    assert!(credentials.contains("calendar", "synthetic-account-a"));
    assert!(credentials.contains("calendar", "synthetic-account-b"));
    assert_eq!(
        runtime.directory("calendar").await.as_deref(),
        Some(names_b.as_slice())
    );

    let permission = DefaultPermissionService::new();
    let origin = CallOrigin {
        session_id: &context.session_id,
        task_id: &context.task_id,
        workspace: &workspace,
    };
    let stale = ToolCall {
        id: "before-account-switch".into(),
        name: "calendar__availability".into(),
        args: json!({}),
        provider_state: None,
    };
    let digest = match registry.invoke(stale.clone(), &context, &permission).await {
        InvocationStatus::NeedsApproval {
            approval_digest, ..
        } => approval_digest,
        _ => String::new(),
    };
    assert!(
        !digest.is_empty(),
        "old tools still request per-call approval"
    );
    permission.record_answer(&origin, &stale.id, &digest, UserAnswer::Approved);
    let calls_before_stale = server.received_requests().await.unwrap().len();
    assert!(matches!(
        registry.invoke(stale, &context, &permission).await,
        InvocationStatus::Completed(result) if result.is_error
    ));
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        calls_before_stale
    );

    runtime.revoke("calendar").await.unwrap();
    assert!(!runtime.contains("calendar").await);
    assert!(!credentials.contains("calendar", "synthetic-account-b"));
    assert!(credentials.contains("calendar", "synthetic-account-a"));
    assert!(credentials.contains("other", "synthetic-account-c"));
    assert!(read_private_directory(&home, "calendar", &partition_b, &names_b).is_none());
    assert_eq!(
        read_private_directory(&home, "other", &partition_c, &names_c),
        Some(names_c)
    );
}

#[tokio::test]
async fn shutdown_disconnects_all_services_without_deleting_credentials_or_cache() {
    let server = Arc::new(MockServer::start().await);
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(response)
        .mount(server.as_ref())
        .await;
    let temporary = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(temporary.path()).unwrap();
    let credentials = Arc::new(MemoryCredentials::default());
    credentials.save_token(
        "calendar",
        "synthetic-account-a",
        "synthetic-mcp-runtime-token-a",
    );
    let partition = mcp_account_partition("synthetic-account-a").unwrap();
    let names = vec!["calendar__availability".to_owned()];
    let runtime = McpRuntime::default();
    insert_public_fixture(&runtime, server.clone(), "public");
    insert_authenticated_fixture(
        &runtime,
        authenticated_fixture_binding(
            "calendar",
            format!("{}/mcp", server.uri()),
            "synthetic-account-a",
            credentials.clone(),
            &home,
        ),
    );
    assert!(runtime.directory("public").await.is_some());
    assert_eq!(
        runtime.directory("calendar").await.as_deref(),
        Some(names.as_slice())
    );
    assert_eq!(
        read_private_directory(&home, "calendar", &partition, &names),
        Some(names.clone())
    );
    assert!(credentials.contains("calendar", "synthetic-account-a"));

    let (first, second) = tokio::join!(runtime.shutdown(), runtime.shutdown());
    assert_eq!(first, Ok(()));
    assert_eq!(second, Ok(()));
    assert_eq!(runtime.service_ids().await, Vec::<String>::new());
    assert!(runtime.directory("public").await.is_none());
    assert!(runtime.directory("calendar").await.is_none());
    assert!(credentials.contains("calendar", "synthetic-account-a"));
    assert_eq!(
        read_private_directory(&home, "calendar", &partition, &names),
        Some(names)
    );
}

#[tokio::test]
async fn slow_service_directory_lookup_does_not_block_another_service_or_snapshot_reads() {
    let slow = Arc::new(MockServer::start().await);
    let fast = Arc::new(MockServer::start().await);
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(|request: &Request| {
            let call: Value = serde_json::from_slice(&request.body).unwrap();
            let result = response(request);
            if matches!(
                call["method"].as_str(),
                Some("initialize" | "server/discover")
            ) {
                result.set_delay(Duration::from_millis(1200))
            } else {
                result
            }
        })
        .mount(slow.as_ref())
        .await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(response)
        .mount(fast.as_ref())
        .await;
    let runtime = Arc::new(McpRuntime::default());
    insert_public_fixture(&runtime, slow, "slow");
    insert_public_fixture(&runtime, fast, "fast");

    let slow_runtime = runtime.clone();
    let slow_lookup = tokio::spawn(async move { slow_runtime.directory("slow").await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_millis(700), runtime.directory("fast"))
            .await
            .unwrap()
            .as_deref(),
        Some([String::from("fast__availability")].as_slice())
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_millis(100), runtime.service_ids())
            .await
            .unwrap(),
        vec!["fast", "slow"]
    );
    assert_eq!(
        slow_lookup.await.unwrap().as_deref(),
        Some([String::from("slow__availability")].as_slice())
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_in_flight_directory_lookup_promptly() {
    let slow = Arc::new(MockServer::start().await);
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(|request: &Request| {
            let call: Value = serde_json::from_slice(&request.body).unwrap();
            let result = response(request);
            if matches!(
                call["method"].as_str(),
                Some("initialize" | "server/discover")
            ) {
                result.set_delay(Duration::from_secs(2))
            } else {
                result
            }
        })
        .mount(slow.as_ref())
        .await;
    let runtime = Arc::new(fixture_runtime(slow, "slow"));
    let lookup_runtime = runtime.clone();
    let lookup = tokio::spawn(async move { lookup_runtime.directory("slow").await });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let shutdown = tokio::time::timeout(Duration::from_millis(500), runtime.shutdown()).await;
    assert!(
        shutdown.is_ok(),
        "shutdown must interrupt a pending handshake"
    );
    assert_eq!(shutdown.unwrap(), Ok(()));
    assert!(lookup.await.unwrap().is_none());
    assert!(runtime.service_ids().await.is_empty());
}

#[tokio::test]
async fn failed_public_reopen_keeps_the_existing_connection_live() {
    let server = Arc::new(MockServer::start().await);
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(response)
        .mount(server.as_ref())
        .await;
    let endpoint = format!("{}/mcp", server.uri());
    let pool = create_pool(
        vec![(
            fixture_binding("office"),
            HttpPeer::fixture(&endpoint, false, None).unwrap(),
        )],
        None,
    )
    .unwrap();
    let reopen: Arc<dyn Fn() -> Option<DirectoryPool> + Send + Sync> = Arc::new(|| None);
    let mut connection = Connection::Public { pool, reopen };

    assert_eq!(
        connection.directory("office").await.as_deref(),
        Some([String::from("office__availability")].as_slice())
    );
    assert_eq!(
        connection.disconnect("office").await,
        Err(McpRuntimeError::Unavailable)
    );
    assert_eq!(
        connection.directory("office").await.as_deref(),
        Some([String::from("office__availability")].as_slice()),
        "a failed replacement must not retire the live connection"
    );
}

#[tokio::test]
async fn revoke_reports_success_when_shutdown_starts_after_credentials_are_deleted() {
    let temporary = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(temporary.path()).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let _release_gate = ReleaseDeleteGateOnDrop(gate.clone());
    let credentials = Arc::new(BlockingDeleteCredentials {
        started: started_tx,
        gate: gate.clone(),
    });
    let runtime = Arc::new(McpRuntime::default());
    insert_authenticated_fixture(
        &runtime,
        authenticated_fixture_binding(
            "office",
            "https://example.com/mcp".into(),
            "synthetic-account-a",
            credentials,
            &home,
        ),
    );

    let revoke_runtime = runtime.clone();
    let revoke = tokio::spawn(async move { revoke_runtime.revoke("office").await });
    tokio::task::spawn_blocking(move || started_rx.recv_timeout(Duration::from_secs(2)))
        .await
        .unwrap()
        .unwrap();

    let mut closing = runtime.closing.subscribe();
    let shutdown_runtime = runtime.clone();
    let shutdown = tokio::spawn(async move { shutdown_runtime.shutdown().await });
    tokio::time::timeout(Duration::from_secs(2), closing.wait_for(|closed| *closed))
        .await
        .unwrap()
        .unwrap();

    let (released, wake) = &*gate;
    *released.lock().unwrap() = true;
    wake.notify_all();

    assert_eq!(revoke.await.unwrap(), Ok(()));
    assert_eq!(shutdown.await.unwrap(), Ok(()));
    assert!(runtime.services.lock().unwrap().is_empty());
}

#[tokio::test]
async fn shutdown_detaches_connections_when_service_close_fails() {
    let pool = create_pool(
        vec![(
            fixture_binding("other"),
            HttpPeer::fixture("http://127.0.0.1:1/mcp", false, None).unwrap(),
        )],
        None,
    )
    .unwrap();
    let runtime = McpRuntime::default();
    let service = Arc::new(AsyncMutex::new(Some(Connection::Public {
        pool,
        reopen: Arc::new(|| None),
    })));
    runtime
        .services
        .lock()
        .unwrap()
        .insert("office".into(), service.clone());

    assert_eq!(runtime.shutdown().await, Err(McpRuntimeError::Unavailable));
    assert!(runtime.services.lock().unwrap().is_empty());
    assert!(service.lock().await.is_none());
}

#[tokio::test]
async fn cancelled_shutdown_can_be_retried_to_detach_connections() {
    let pool = create_pool(
        vec![(
            fixture_binding("office"),
            HttpPeer::fixture("http://127.0.0.1:1/mcp", false, None).unwrap(),
        )],
        None,
    )
    .unwrap();
    let runtime = Arc::new(McpRuntime::default());
    let service = Arc::new(AsyncMutex::new(Some(Connection::Public {
        pool,
        reopen: Arc::new(|| None),
    })));
    runtime
        .services
        .lock()
        .unwrap()
        .insert("office".into(), service.clone());

    let guard = service.lock().await;
    let shutdown_runtime = runtime.clone();
    let shutdown = tokio::spawn(async move { shutdown_runtime.shutdown().await });
    let mut closing = runtime.closing.subscribe();
    tokio::time::timeout(Duration::from_secs(2), closing.wait_for(|closed| *closed))
        .await
        .unwrap()
        .unwrap();
    shutdown.abort();
    assert!(shutdown.await.unwrap_err().is_cancelled());
    drop(guard);

    assert_eq!(runtime.shutdown().await, Ok(()));
    assert!(runtime.services.lock().unwrap().is_empty());
    assert!(service.lock().await.is_none());
}

#[tokio::test]
async fn register_tool_preserves_only_fixed_pool_error_codes() {
    let missing_server = Arc::new(MockServer::start().await);
    let unavailable = fixture_runtime(missing_server, "unavailable");
    let home = tempfile::tempdir().unwrap();
    assert_eq!(
        unavailable
            .register_tool(
                &mut ToolRegistry::at(home.path()),
                "unavailable",
                "availability",
                json!({"type":"object"}),
            )
            .await,
        Err("mcp_unavailable".into())
    );

    let server = Arc::new(MockServer::start().await);
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(response)
        .mount(server.as_ref())
        .await;
    let runtime = fixture_runtime(server, "office");
    assert_eq!(
        runtime
            .register_tool(
                &mut ToolRegistry::at(home.path()),
                "office",
                "not-discovered",
                json!({"type":"object"}),
            )
            .await,
        Err("mcp_tool_not_discovered".into())
    );

    let mut registry = ToolRegistry::at(home.path());
    let schema = json!({"type":"object","properties":{},"additionalProperties":false});
    runtime
        .register_tool(&mut registry, "office", "availability", schema.clone())
        .await
        .unwrap();
    assert_eq!(
        runtime
            .register_tool(&mut registry, "office", "availability", schema)
            .await,
        Err("mcp_registration_failed".into()),
        "dynamic registry errors must remain folded into a safe error"
    );
}
