use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use serde::Serialize;
use serde_json::Value;
use tauri::State;
use thalion_core::store::{
    McpCredentialStore, McpPrivateDirectoryCache, mcp_account_partition, validate_mcp_account,
};
use thalion_mcp::{
    AuthenticatedHttpBinding, DirectoryBinding, HttpDirectoryBinding, McpRuntime, McpRuntimeError,
    is_public_https_endpoint,
};
use thalion_providers::mcp_credentials::McpKeyringCredentialStore;
use thalion_tools::ToolRegistry;

const BUILT_INS: [(&str, &str, &str); 2] = [
    ("mail", "settings.mcp.mail", "oauth"),
    ("calendar", "settings.mcp.calendar", "oauth"),
];
const CUSTOM_LIMIT: usize = 16;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServiceView {
    pub id: String,
    pub name: String,
    pub name_key: Option<String>,
    pub category_key: String,
    pub transport_key: String,
    pub builtin: bool,
    pub enabled: bool,
    pub has_authorization: bool,
    pub auth_mode: String,
    pub connection_status: String,
    pub requires_per_call_approval: bool,
}

struct CustomService {
    name: String,
    endpoint: String,
    requires_auth: bool,
}
#[derive(Default)]
struct CatalogState {
    custom: BTreeMap<String, CustomService>,
    enabled: BTreeSet<String>,
    accounts: BTreeMap<String, String>,
    busy: BTreeSet<String>,
    runtime_registered: BTreeSet<String>,
    approved_tools: BTreeMap<String, BTreeMap<String, Value>>,
    document_generation: u64,
}

#[cfg(test)]
type RegistrationHook = Box<dyn FnOnce(&mut ToolRegistry) + Send>;

/// A tool declaration approved by trusted Rust host code for one MCP service.
#[derive(Clone)]
pub struct McpToolSpec {
    pub name: String,
    pub schema: Value,
}

impl fmt::Debug for McpToolSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpToolSpec")
            .field("name", &self.name)
            .finish()
    }
}

/// Host-owned authorization state. No service URL, account, or credential is projected to the WebView.
#[derive(Clone)]
pub struct McpStoreHost {
    home: PathBuf,
    credentials: Arc<dyn McpCredentialStore>,
    state: Arc<Mutex<CatalogState>>,
    idle: Arc<tokio::sync::Notify>,
    revoke_gate: Arc<tokio::sync::Mutex<()>>,
    runtime: Arc<McpRuntime>,
    closed: Arc<AtomicBool>,
    #[cfg(test)]
    registration_hook: Arc<Mutex<Option<RegistrationHook>>>,
}

impl McpStoreHost {
    pub fn new(home: PathBuf) -> Self {
        Self::with_credentials(home, Arc::new(McpKeyringCredentialStore))
    }

    pub fn with_credentials(home: PathBuf, credentials: Arc<dyn McpCredentialStore>) -> Self {
        Self {
            home,
            credentials,
            state: Arc::default(),
            idle: Arc::new(tokio::sync::Notify::new()),
            revoke_gate: Arc::default(),
            runtime: Arc::new(McpRuntime::default()),
            closed: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            registration_hook: Arc::default(),
        }
    }

    pub fn list(&self) -> Result<Vec<McpServiceView>, &'static str> {
        let state = self.state.lock().map_err(|_| "unavailable")?;
        let mut rows = Vec::with_capacity(BUILT_INS.len() + state.custom.len());
        for (id, name_key, auth_mode) in BUILT_INS {
            rows.push(project(
                id,
                "",
                Some(name_key),
                "settings.mcp.productivity",
                true,
                auth_mode,
                &state,
            ));
        }
        for (id, service) in &state.custom {
            rows.push(project(
                id,
                &service.name,
                None,
                "settings.mcp.custom",
                false,
                if service.requires_auth {
                    "oauth"
                } else {
                    "public"
                },
                &state,
            ));
        }
        rows.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(rows)
    }

    /// Synchronous compatibility API. Disabling a registered route returns `busy`;
    /// callers that need a completed transport shutdown must use `set_enabled`.
    pub fn toggle(&self, id: &str, enabled: bool) -> Result<(), &'static str> {
        self.ensure_open()?;
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        if state.busy.contains(id) {
            return Err("busy");
        }
        if !known_service(id, &state) {
            return Err("not_found");
        }
        if !enabled && state.runtime_registered.contains(id) {
            return Err("busy");
        }
        if enabled {
            state.enabled.insert(id.to_owned());
        } else {
            state.enabled.remove(id);
        }
        Ok(())
    }

    /// Change enablement and wait for an active HTTPS connection to disconnect when disabling.
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), &'static str> {
        self.ensure_open()?;
        let registered = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            if state.busy.contains(id) {
                return Err("busy");
            }
            if !known_service(id, &state) {
                return Err("not_found");
            }
            if enabled {
                state.enabled.insert(id.to_owned());
                return Ok(());
            }
            if !state.runtime_registered.contains(id) {
                state.enabled.remove(id);
                return Ok(());
            }
            state.busy.insert(id.to_owned());
            true
        };
        let _busy = BusyGuard {
            state: self.state.clone(),
            idle: self.idle.clone(),
            id: id.to_owned(),
        };
        if registered {
            self.runtime.disconnect(id).await.map_err(runtime_error)?;
        }
        self.ensure_open()?;
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        state.enabled.remove(id);
        Ok(())
    }

    /// Called only by a future host-owned OAuth completion path, never by the WebView.
    pub fn bind_account(&self, id: &str, account: &str) -> Result<(), &'static str> {
        self.ensure_open()?;
        validate_mcp_account(account).map_err(|_| "invalid_account")?;
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        if state.busy.contains(id) {
            return Err("busy");
        }
        let oauth = BUILT_INS.iter().any(|(service, _, _)| *service == id)
            || state
                .custom
                .get(id)
                .is_some_and(|service| service.requires_auth);
        if !oauth || !known_service(id, &state) {
            return Err("not_found");
        }
        if state.accounts.get(id).is_some_and(|bound| bound != account) {
            return Err("busy");
        }
        state.accounts.insert(id.to_owned(), account.to_owned());
        Ok(())
    }

    pub fn add_custom(
        &self,
        id: &str,
        name: &str,
        endpoint: &str,
        requires_auth: bool,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        if !valid_id(id) {
            return Err("invalid_id");
        }
        if name.is_empty()
            || name.trim() != name
            || name.chars().count() > 64
            || name.chars().any(char::is_control)
        {
            return Err("invalid_name");
        }
        if !public_https_endpoint(endpoint) {
            return Err("invalid_url");
        }
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        if known_service(id, &state) {
            return Err("duplicate");
        }
        if state.custom.len() >= CUSTOM_LIMIT {
            return Err("limit_reached");
        }
        state.custom.insert(
            id.to_owned(),
            CustomService {
                name: name.to_owned(),
                endpoint: endpoint.to_owned(),
                requires_auth,
            },
        );
        Ok(())
    }

    /// Store tool declarations supplied by trusted host code, never by WebView commands.
    pub fn set_approved_tools(
        &self,
        id: &str,
        tools: Vec<McpToolSpec>,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        let mut approved = BTreeMap::new();
        for tool in tools {
            if tool.name.is_empty()
                || tool.name.len() > 96
                || !tool
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            {
                return Err("invalid_tool_name");
            }
            if approved.insert(tool.name, tool.schema).is_some() {
                return Err("duplicate_tool");
            }
        }
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        if state.busy.contains(id) {
            return Err("busy");
        }
        if !known_service(id, &state) {
            return Err("not_found");
        }
        state.approved_tools.insert(id.to_owned(), approved);
        Ok(())
    }

    pub async fn revoke(&self, id: &str) -> Result<(), &'static str> {
        self.ensure_open()?;
        self.retire(id, false).await
    }

    pub async fn remove_custom(&self, id: &str) -> Result<(), &'static str> {
        self.ensure_open()?;
        self.retire(id, true).await
    }

    async fn retire(&self, id: &str, remove: bool) -> Result<(), &'static str> {
        self.ensure_open()?;
        let gate = self.revoke_gate.clone().lock_owned().await;
        let (account, runtime_registered) = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            let exists = if remove {
                state.custom.contains_key(id)
            } else {
                known_service(id, &state)
            };
            if !exists {
                return Err("not_found");
            }
            if !state.busy.insert(id.to_owned()) {
                return Err("busy");
            }
            state.enabled.remove(id);
            (
                state.accounts.get(id).cloned(),
                state.runtime_registered.contains(id),
            )
        };
        let state = self.state.clone();
        let home = canonical_home_if_present(&self.home)?;
        let credentials = self.credentials.clone();
        let runtime = self.runtime.clone();
        let operation_id = id.to_owned();
        let worker_id = operation_id.clone();
        let busy = BusyGuard {
            state: state.clone(),
            idle: self.idle.clone(),
            id: operation_id.clone(),
        };
        tauri::async_runtime::spawn(async move {
            let _gate = gate;
            let result = if runtime_registered {
                runtime.revoke(&worker_id).await.map_err(runtime_error)
            } else if let Some(account) = account {
                tauri::async_runtime::spawn_blocking(move || {
                    validate_mcp_account(&account).map_err(|_| "unavailable")?;
                    let partition = mcp_account_partition(&account).map_err(|_| "unavailable")?;
                    if let Some(home) = home {
                        McpPrivateDirectoryCache::open_at(&home)
                            .and_then(|cache| cache.clear_partition(&worker_id, &partition))
                            .map_err(|_| "unavailable")?;
                    }
                    credentials
                        .delete(&worker_id, &account)
                        .map_err(|_| "unavailable")
                })
                .await
                .map_err(|_| "unavailable")?
            } else {
                Ok(())
            };
            if result.is_ok() {
                let mut state = match state.lock() {
                    Ok(state) => state,
                    Err(poisoned) => poisoned.into_inner(),
                };
                state.accounts.remove(&operation_id);
                state.runtime_registered.remove(&operation_id);
                state.approved_tools.remove(&operation_id);
                if remove {
                    state.custom.remove(&operation_id);
                    state.enabled.remove(&operation_id);
                }
            }
            drop(busy);
            result
        })
        .await
        .map_err(|_| "unavailable")?
    }

    /// Clear document-scoped enablement while preserving host-owned services and account bindings.
    pub fn reset_document(&self) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let busy_state = self.state.clone();
        let ids = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            state.document_generation = state.document_generation.wrapping_add(1);
            state.enabled.clear();
            let registered = state.runtime_registered.iter().cloned().collect::<Vec<_>>();
            let mut disconnect = Vec::new();
            for id in registered {
                let acquired_busy = state.busy.insert(id.clone());
                let busy = acquired_busy.then(|| BusyGuard {
                    state: busy_state.clone(),
                    idle: self.idle.clone(),
                    id: id.clone(),
                });
                disconnect.push((id, busy));
            }
            disconnect
        };
        if ids.is_empty() {
            return;
        }
        let runtime = self.runtime.clone();
        tauri::async_runtime::spawn(async move {
            for (id, busy) in ids {
                let Some(_busy) = busy else {
                    continue;
                };
                let _ = runtime.disconnect(&id).await;
            }
        });
    }

    /// Register a runtime route using a directory policy supplied by trusted host code.
    pub async fn register_public_runtime(
        &self,
        id: &str,
        directory: DirectoryBinding,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        if directory.local_id != id {
            return Err("invalid_binding");
        }
        let (endpoint, generation) = self.begin_registration(id, false)?;
        let _busy = BusyGuard {
            state: self.state.clone(),
            idle: self.idle.clone(),
            id: id.to_owned(),
        };
        let result = self
            .runtime
            .register_public_https(HttpDirectoryBinding {
                directory,
                endpoint,
            })
            .await;
        self.finish_registration(id, result, generation).await
    }

    /// Register an account-bound runtime route using a host-approved directory policy.
    pub async fn register_authenticated_runtime(
        &self,
        id: &str,
        directory: DirectoryBinding,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        if directory.local_id != id {
            return Err("invalid_binding");
        }
        let (endpoint, generation) = self.begin_registration(id, true)?;
        let _busy = BusyGuard {
            state: self.state.clone(),
            idle: self.idle.clone(),
            id: id.to_owned(),
        };
        let account = self
            .state
            .lock()
            .map_err(|_| "unavailable")?
            .accounts
            .get(id)
            .cloned()
            .ok_or("not_authenticated")?;
        let home = canonical_home(&self.home)?;
        let partition = mcp_account_partition(&account).map_err(|_| "unavailable")?;
        let result = self
            .runtime
            .register_authenticated_https(AuthenticatedHttpBinding {
                directory,
                endpoint,
                account,
                account_partition: partition,
                credentials: self.credentials.clone(),
                private_cache_home: Some(home),
            })
            .await;
        self.finish_registration(id, result, generation).await
    }

    fn begin_registration(
        &self,
        id: &str,
        requires_auth: bool,
    ) -> Result<(String, u64), &'static str> {
        self.ensure_open()?;
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("unavailable");
        }
        if state.busy.contains(id) {
            return Err("busy");
        }
        let endpoint = state
            .custom
            .get(id)
            .filter(|service| service.requires_auth == requires_auth)
            .map(|service| service.endpoint.clone())
            .ok_or("not_found")?;
        if requires_auth && !state.accounts.contains_key(id) {
            return Err("not_authenticated");
        }
        if state.runtime_registered.contains(id) {
            return Err("duplicate");
        }
        state.busy.insert(id.to_owned());
        Ok((endpoint, state.document_generation))
    }

    async fn finish_registration(
        &self,
        id: &str,
        result: Result<(), McpRuntimeError>,
        generation: u64,
    ) -> Result<(), &'static str> {
        result.map_err(runtime_error)?;
        let reset_during_registration = {
            self.ensure_open()?;
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            state.runtime_registered.insert(id.to_owned());
            state.document_generation != generation
        };
        if reset_during_registration {
            self.runtime.disconnect(id).await.map_err(runtime_error)?;
        }
        Ok(())
    }

    /// Switch an OAuth account, removing the previous account's private directory partition.
    pub async fn switch_account(&self, id: &str, account: &str) -> Result<(), &'static str> {
        self.ensure_open()?;
        validate_mcp_account(account).map_err(|_| "invalid_account")?;
        let (old_account, registered, generation) = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            if state.busy.contains(id) {
                return Err("busy");
            }
            let oauth = BUILT_INS.iter().any(|(service, _, _)| *service == id)
                || state
                    .custom
                    .get(id)
                    .is_some_and(|service| service.requires_auth);
            if !oauth || !known_service(id, &state) {
                return Err("not_found");
            }
            let old = state.accounts.get(id).cloned();
            if old.as_deref() == Some(account) {
                return Ok(());
            }
            state.busy.insert(id.to_owned());
            (
                old,
                state.runtime_registered.contains(id),
                state.document_generation,
            )
        };
        let _busy = BusyGuard {
            state: self.state.clone(),
            idle: self.idle.clone(),
            id: id.to_owned(),
        };
        let partition = mcp_account_partition(account).map_err(|_| "unavailable")?;
        if registered {
            self.runtime
                .switch_account(id, account.to_owned(), partition)
                .await
                .map_err(runtime_error)?;
        } else if let Some(old_account) = old_account {
            let old_partition = mcp_account_partition(&old_account).map_err(|_| "unavailable")?;
            if let Some(home) = canonical_home_if_present(&self.home)? {
                let service = id.to_owned();
                tokio::task::spawn_blocking(move || {
                    McpPrivateDirectoryCache::open_at(&home)
                        .and_then(|cache| cache.clear_partition(&service, &old_partition))
                        .map_err(|_| "unavailable")
                })
                .await
                .map_err(|_| "unavailable")??;
            }
        }
        self.ensure_open()?;
        let reset_during_switch = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            state.accounts.insert(id.to_owned(), account.to_owned());
            state.document_generation != generation
        };
        if reset_during_switch && registered {
            self.runtime.disconnect(id).await.map_err(runtime_error)?;
        }
        Ok(())
    }

    /// Register a discovered tool only for a service enabled by the host.
    pub async fn register_enabled_tool(
        &self,
        registry: &mut ToolRegistry,
        id: &str,
        name: &str,
        schema: Value,
    ) -> Result<(), &'static str> {
        self.ensure_open()?;
        let generation = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
            if self.closed.load(Ordering::Acquire) {
                return Err("unavailable");
            }
            if state.busy.contains(id) {
                return Err("busy");
            }
            if !state.enabled.contains(id) {
                return Err("not_enabled");
            }
            if !state.busy.insert(id.to_owned()) {
                return Err("busy");
            }
            state.document_generation
        };
        let _busy = BusyGuard {
            state: self.state.clone(),
            idle: self.idle.clone(),
            id: id.to_owned(),
        };
        let previous = registry
            .schemas("")
            .into_iter()
            .map(|schema| schema.name)
            .collect::<BTreeSet<_>>();
        #[cfg(test)]
        let test_hook = self
            .registration_hook
            .lock()
            .map_err(|_| "unavailable")?
            .take();
        #[cfg(test)]
        if let Some(hook) = test_hook {
            hook(registry);
        } else {
            self.register_runtime_tool(registry, id, name, schema)
                .await?;
        }
        #[cfg(not(test))]
        self.register_runtime_tool(registry, id, name, schema)
            .await?;
        self.finish_tool_registration(registry, id, generation, &previous)
    }

    async fn register_runtime_tool(
        &self,
        registry: &mut ToolRegistry,
        id: &str,
        name: &str,
        schema: Value,
    ) -> Result<(), &'static str> {
        self.runtime
            .register_tool(registry, id, name, schema)
            .await
            .map_err(|error| match error.as_str() {
                "mcp_unavailable" => "unavailable",
                "mcp_not_found" => "not_found",
                "mcp_tool_not_discovered" => "mcp_tool_not_discovered",
                _ => "unavailable",
            })
    }

    /// Register approved tools for active services, skipping individual failures.
    pub async fn register_enabled_tools(
        &self,
        registry: &mut ToolRegistry,
        cancel: &thalion_core::tool::CancelToken,
    ) -> usize {
        if self.closed.load(Ordering::Acquire) || cancel.is_cancelled() {
            return 0;
        }
        let candidates = {
            let Ok(state) = self.state.lock() else {
                return 0;
            };
            if self.closed.load(Ordering::Acquire) {
                return 0;
            }
            state
                .enabled
                .iter()
                .filter(|id| state.runtime_registered.contains(*id))
                .filter_map(|id| {
                    state.approved_tools.get(id).map(|tools| {
                        tools
                            .iter()
                            .map(|(name, schema)| (id.clone(), name.clone(), schema.clone()))
                            .collect::<Vec<_>>()
                    })
                })
                .flatten()
                .collect::<Vec<_>>()
        };
        if candidates.is_empty() {
            return 0;
        }

        let mut added: Vec<String> = Vec::new();
        let mut registered = 0;
        for (id, name, schema) in candidates {
            if cancel.is_cancelled() {
                for added_name in added {
                    registry.remove(&added_name);
                }
                return 0;
            }
            let previous = registry
                .schemas("")
                .into_iter()
                .map(|schema| schema.name)
                .collect::<BTreeSet<_>>();
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    for tool_name in registry
                        .schemas("")
                        .into_iter()
                        .map(|schema| schema.name)
                        .filter(|tool_name| !previous.contains(tool_name))
                    {
                        registry.remove(&tool_name);
                    }
                    for added_name in added {
                        registry.remove(&added_name);
                    }
                    return 0;
                }
                result = self.register_enabled_tool(registry, &id, &name, schema) => result,
            };
            if result.is_ok() {
                added.extend(
                    registry
                        .schemas("")
                        .into_iter()
                        .map(|schema| schema.name)
                        .filter(|tool_name| !previous.contains(tool_name)),
                );
                if cancel.is_cancelled() {
                    for added_name in added {
                        registry.remove(&added_name);
                    }
                    return 0;
                }
                registered += 1;
            } else {
                for tool_name in registry
                    .schemas("")
                    .into_iter()
                    .map(|schema| schema.name)
                    .filter(|tool_name| !previous.contains(tool_name))
                {
                    registry.remove(&tool_name);
                }
            }
        }
        registered
    }

    fn finish_tool_registration(
        &self,
        registry: &mut ToolRegistry,
        id: &str,
        generation: u64,
        previous: &BTreeSet<String>,
    ) -> Result<(), &'static str> {
        let still_enabled = self.state.lock().is_ok_and(|state| {
            !self.closed.load(Ordering::Acquire)
                && state.document_generation == generation
                && state.enabled.contains(id)
        });
        if still_enabled {
            return Ok(());
        }
        for name in registry
            .schemas("")
            .into_iter()
            .map(|schema| schema.name)
            .filter(|name| !previous.contains(name))
            .collect::<Vec<_>>()
        {
            registry.remove(&name);
        }
        Err("unavailable")
    }

    pub async fn runtime_contains(&self, id: &str) -> bool {
        self.runtime.contains(id).await
    }

    pub async fn shutdown(&self) -> Result<(), &'static str> {
        self.closed.store(true, Ordering::Release);
        loop {
            let mut notified = std::pin::pin!(self.idle.notified());
            notified.as_mut().enable();
            let busy = {
                let state = self.state.lock().map_err(|_| "unavailable")?;
                !state.busy.is_empty()
            };
            if !busy {
                break;
            }
            notified.await;
        }
        if let Ok(mut state) = self.state.lock() {
            state.enabled.clear();
            state.runtime_registered.clear();
        }
        self.runtime.shutdown().await.map_err(runtime_error)
    }

    fn ensure_open(&self) -> Result<(), &'static str> {
        if self.closed.load(Ordering::Acquire) {
            Err("unavailable")
        } else {
            Ok(())
        }
    }
}

struct BusyGuard {
    state: Arc<Mutex<CatalogState>>,
    idle: Arc<tokio::sync::Notify>,
    id: String,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.busy.remove(&self.id);
        drop(state);
        self.idle.notify_waiters();
    }
}

fn project(
    id: &str,
    name: &str,
    name_key: Option<&str>,
    category_key: &str,
    builtin: bool,
    auth_mode: &str,
    state: &CatalogState,
) -> McpServiceView {
    let enabled = state.enabled.contains(id);
    let has_authorization = state.accounts.contains_key(id);
    let connection_status = if !enabled {
        "disabled"
    } else if auth_mode == "oauth" && !state.accounts.contains_key(id) {
        "needs_authorization"
    } else {
        "allowed"
    };
    McpServiceView {
        id: id.to_owned(),
        name: name.to_owned(),
        name_key: name_key.map(str::to_owned),
        category_key: category_key.to_owned(),
        transport_key: "settings.mcp.transportHttp".to_owned(),
        builtin,
        enabled,
        has_authorization,
        auth_mode: auth_mode.to_owned(),
        connection_status: connection_status.to_owned(),
        requires_per_call_approval: true,
    }
}

fn known_service(id: &str, state: &CatalogState) -> bool {
    BUILT_INS.iter().any(|(builtin, _, _)| *builtin == id) || state.custom.contains_key(id)
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 48
        && !value.contains("__")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
}

fn public_https_endpoint(raw: &str) -> bool {
    if !is_public_https_endpoint(raw) {
        return false;
    }
    let Ok(url) = tauri::Url::parse(raw) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    // Keep the legacy desktop block on all of 192.0.0.0/16 while using the
    // shared MCP endpoint policy for every other scheme, host, and address rule.
    let address = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => Some(address),
        Ok(IpAddr::V6(address)) => address.to_ipv4_mapped(),
        Err(_) => None,
    };
    !address.is_some_and(|address| address.octets()[0] == 192 && address.octets()[1] == 0)
}

fn runtime_error(error: McpRuntimeError) -> &'static str {
    match error {
        McpRuntimeError::AlreadyRegistered => "duplicate",
        McpRuntimeError::NotFound => "not_found",
        McpRuntimeError::NotAuthenticated => "not_authenticated",
        McpRuntimeError::InvalidBinding => "invalid_binding",
        McpRuntimeError::Closed | McpRuntimeError::Unavailable => "unavailable",
    }
}

fn canonical_home(home: &Path) -> Result<PathBuf, &'static str> {
    if !home.is_absolute() {
        return Err("unavailable");
    }
    std::fs::canonicalize(home).map_err(|_| "unavailable")
}

fn canonical_home_if_present(home: &Path) -> Result<Option<PathBuf>, &'static str> {
    if !home.is_absolute() {
        return Err("unavailable");
    }
    match std::fs::canonicalize(home) {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("unavailable"),
    }
}

#[tauri::command]
pub(crate) fn list_mcp_store(
    host: State<'_, McpStoreHost>,
) -> Result<Vec<McpServiceView>, &'static str> {
    host.list()
}

#[tauri::command]
pub(crate) async fn toggle_mcp_service(
    host: State<'_, McpStoreHost>,
    id: String,
    enabled: bool,
) -> Result<(), &'static str> {
    host.set_enabled(&id, enabled).await
}

#[tauri::command]
pub(crate) async fn revoke_mcp_service(
    host: State<'_, McpStoreHost>,
    id: String,
) -> Result<(), &'static str> {
    host.revoke(&id).await
}

#[tauri::command]
pub(crate) fn add_custom_mcp_service(
    host: State<'_, McpStoreHost>,
    id: String,
    name: String,
    endpoint_url: String,
    requires_auth: bool,
) -> Result<(), &'static str> {
    host.add_custom(&id, &name, &endpoint_url, requires_auth)
}

#[tauri::command]
pub(crate) async fn remove_custom_mcp_service(
    host: State<'_, McpStoreHost>,
    id: String,
) -> Result<(), &'static str> {
    host.remove_custom(&id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::json;
    use thalion_core::store::{McpCredentialError, McpSecretToken};
    use thalion_core::tool::{
        AccessKind, AccessRequest, CancelToken, Tool, ToolCtx, ToolErrorCode, ToolResult,
    };

    struct RegisteredFixture;

    #[async_trait]
    impl Tool for RegisteredFixture {
        fn name(&self) -> &str {
            "race__availability"
        }

        fn schema(&self) -> Value {
            json!({"type":"object","properties":{},"required":[],"additionalProperties":false})
        }

        fn access(&self, _args: &Value) -> AccessRequest {
            AccessRequest {
                kind: AccessKind::Read,
                paths: Vec::new(),
                argv: None,
            }
        }

        async fn run(&self, _args: Value, _ctx: &ToolCtx) -> ToolResult {
            ToolResult {
                content: "fixture".to_owned(),
                is_error: true,
                error_code: Some(ToolErrorCode::InvalidArguments),
                artifact_id: None,
            }
        }
    }

    #[tokio::test]
    async fn stale_tool_registration_rolls_back_after_document_races() {
        for invalidation in ["reset", "disabled", "shutdown"] {
            let home = tempfile::tempdir().unwrap();
            let host =
                McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(TestCredentials));
            host.add_custom(
                "race",
                "Race fixture",
                "https://race.example.org/mcp",
                false,
            )
            .unwrap();
            host.toggle("race", true).unwrap();
            host.set_approved_tools(
                "race",
                vec![McpToolSpec {
                    name: "availability".to_owned(),
                    schema: json!({"type":"object","properties":{},"required":[],"additionalProperties":false}),
                }],
            )
            .unwrap();

            let mut registry = ToolRegistry::new();
            let after_registration = host.clone();
            *host.registration_hook.lock().unwrap() = Some(Box::new(move |registry| {
                registry.register(Arc::new(RegisteredFixture)).unwrap();
                match invalidation {
                    "reset" => after_registration.reset_document(),
                    "disabled" => {
                        after_registration
                            .state
                            .lock()
                            .unwrap()
                            .enabled
                            .remove("race");
                    }
                    "shutdown" => after_registration.closed.store(true, Ordering::Release),
                    _ => unreachable!(),
                }
            }));
            assert_eq!(
                host.register_enabled_tool(
                    &mut registry,
                    "race",
                    "availability",
                    json!({"type":"object","properties":{},"required":[],"additionalProperties":false}),
                )
                .await,
                Err("unavailable"),
                "{invalidation} should invalidate registration"
            );
            assert!(!registry.contains("race__availability"));
            if invalidation == "shutdown" {
                host.shutdown().await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn disabling_during_tool_registration_is_busy_and_keeps_the_route() {
        let home = tempfile::tempdir().unwrap();
        let host =
            McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(TestCredentials));
        host.add_custom(
            "race",
            "Race fixture",
            "https://race.example.org/mcp",
            false,
        )
        .unwrap();
        host.toggle("race", true).unwrap();
        let after_registration = host.clone();
        let disable_result = Arc::new(Mutex::new(None));
        let saved_result = disable_result.clone();
        *host.registration_hook.lock().unwrap() = Some(Box::new(move |registry| {
            registry.register(Arc::new(RegisteredFixture)).unwrap();
            *saved_result.lock().unwrap() = Some(after_registration.toggle("race", false));
        }));

        let mut registry = ToolRegistry::new();
        assert_eq!(
            host.register_enabled_tool(
                &mut registry,
                "race",
                "availability",
                json!({"type":"object","properties":{},"required":[],"additionalProperties":false}),
            )
            .await,
            Ok(())
        );
        assert_eq!(*disable_result.lock().unwrap(), Some(Err("busy")));
        assert!(registry.contains("race__availability"));
    }

    #[tokio::test]
    async fn batch_registration_filters_routes_and_rolls_back_on_cancellation() {
        let home = tempfile::tempdir().unwrap();
        let host =
            McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(TestCredentials));
        for id in ["race", "disabled", "not-registered"] {
            host.add_custom(id, "Batch fixture", "https://batch.example.org/mcp", false)
                .unwrap();
            host.set_approved_tools(
                id,
                vec![McpToolSpec {
                    name: "availability".to_owned(),
                    schema: json!({"type":"object","properties":{},"required":[],"additionalProperties":false}),
                }],
            )
            .unwrap();
        }
        host.toggle("race", true).unwrap();
        host.toggle("disabled", true).unwrap();
        host.toggle("disabled", false).unwrap();
        host.toggle("not-registered", true).unwrap();
        assert!(
            host.state
                .lock()
                .unwrap()
                .approved_tools
                .contains_key("disabled")
        );
        host.state
            .lock()
            .unwrap()
            .runtime_registered
            .insert("race".to_owned());
        let cancel = CancelToken::new();
        let mut registry = ToolRegistry::new();
        *host.registration_hook.lock().unwrap() = Some(Box::new(|registry| {
            registry.register(Arc::new(RegisteredFixture)).unwrap();
        }));
        assert_eq!(host.register_enabled_tools(&mut registry, &cancel).await, 1);
        assert!(registry.contains("race__availability"));
        assert!(!registry.contains("disabled__availability"));
        assert!(!registry.contains("not-registered__availability"));

        let cancelled_home = tempfile::tempdir().unwrap();
        let cancelled_host = McpStoreHost::with_credentials(
            cancelled_home.path().to_owned(),
            Arc::new(TestCredentials),
        );
        cancelled_host
            .add_custom(
                "race",
                "Batch fixture",
                "https://batch.example.org/mcp",
                false,
            )
            .unwrap();
        cancelled_host.toggle("race", true).unwrap();
        cancelled_host
            .set_approved_tools(
                "race",
                vec![McpToolSpec {
                    name: "availability".to_owned(),
                    schema: json!({"type":"object","properties":{},"required":[],"additionalProperties":false}),
                }],
            )
            .unwrap();
        cancelled_host
            .state
            .lock()
            .unwrap()
            .runtime_registered
            .insert("race".to_owned());
        let cancel = CancelToken::new();
        let after_registration = cancel.clone();
        *cancelled_host.registration_hook.lock().unwrap() = Some(Box::new(move |registry| {
            registry.register(Arc::new(RegisteredFixture)).unwrap();
            after_registration.cancel();
        }));
        let mut cancelled_registry = ToolRegistry::new();
        assert_eq!(
            cancelled_host
                .register_enabled_tools(&mut cancelled_registry, &cancel)
                .await,
            0
        );
        assert!(!cancelled_registry.contains("race__availability"));
    }

    #[tokio::test]
    async fn revoke_and_custom_removal_clear_approved_tool_declarations() {
        let home = tempfile::tempdir().unwrap();
        let host =
            McpStoreHost::with_credentials(home.path().to_owned(), Arc::new(TestCredentials));
        host.add_custom(
            "retire-me",
            "Retire fixture",
            "https://retire.example.org/mcp",
            false,
        )
        .unwrap();
        let spec = || McpToolSpec {
            name: "availability".to_owned(),
            schema: json!({"type":"object","properties":{},"required":[],"additionalProperties":false}),
        };
        host.set_approved_tools("mail", vec![spec()]).unwrap();
        host.set_approved_tools("retire-me", vec![spec()]).unwrap();

        host.revoke("mail").await.unwrap();
        host.remove_custom("retire-me").await.unwrap();
        let state = host.state.lock().unwrap();
        assert!(!state.approved_tools.contains_key("mail"));
        assert!(!state.approved_tools.contains_key("retire-me"));
    }

    struct TestCredentials;

    impl McpCredentialStore for TestCredentials {
        fn load(
            &self,
            _service: &str,
            _account: &str,
        ) -> Result<McpSecretToken, McpCredentialError> {
            Err(McpCredentialError::Missing)
        }

        fn save(
            &self,
            _service: &str,
            _account: &str,
            _token: &McpSecretToken,
        ) -> Result<(), McpCredentialError> {
            Ok(())
        }

        fn delete(&self, _service: &str, _account: &str) -> Result<(), McpCredentialError> {
            Ok(())
        }
    }
}
