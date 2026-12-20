//! A host-owned registry for public and account-bound HTTPS MCP services.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, Mutex},
};

use serde_json::Value;
use thalion_tools::ToolRegistry;
use tokio::sync::{Mutex as AsyncMutex, OnceCell, OwnedMutexGuard, watch};

use crate::{
    AuthenticatedHttpBinding, AuthenticatedHttpPool, DirectoryPool, HttpDirectoryBinding,
    McpCredentialError, keyring_service_name,
};

/// A fixed, sanitized error from the MCP HTTPS runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpRuntimeError {
    Closed,
    AlreadyRegistered,
    NotFound,
    InvalidBinding,
    NotAuthenticated,
    Unavailable,
}

impl fmt::Display for McpRuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Closed => "MCP runtime is closed",
            Self::AlreadyRegistered => "MCP service is already registered",
            Self::NotFound => "MCP service was not found",
            Self::InvalidBinding => "MCP service binding is invalid",
            Self::NotAuthenticated => "MCP service is not authenticated",
            Self::Unavailable => "MCP service is unavailable",
        })
    }
}

impl std::error::Error for McpRuntimeError {}

type PublicFactory = Arc<dyn Fn() -> Option<DirectoryPool> + Send + Sync>;
type Service = Arc<ServiceEntry>;

struct ServiceEntry {
    connection: Arc<AsyncMutex<Option<Connection>>>,
    stopping: watch::Sender<bool>,
}

impl ServiceEntry {
    fn new(connection: Connection) -> Self {
        let (stopping, _) = watch::channel(false);
        Self {
            connection: Arc::new(AsyncMutex::new(Some(connection))),
            stopping,
        }
    }

    async fn lock(&self) -> tokio::sync::MutexGuard<'_, Option<Connection>> {
        self.connection.lock().await
    }
}

enum Connection {
    Public {
        pool: DirectoryPool,
        reopen: PublicFactory,
    },
    Authenticated(Box<AuthenticatedHttpPool>),
}

impl Connection {
    async fn directory(&self, id: &str) -> Option<Arc<[String]>> {
        match self {
            Self::Public { pool, .. } => pool.directory(id).await,
            Self::Authenticated(pool) => pool.directory().await,
        }
    }

    async fn refresh_directory(
        &mut self,
        id: &str,
        on_started: impl FnOnce(),
    ) -> Option<Arc<[String]>> {
        match self {
            Self::Public { pool, reopen } => {
                if !pool.discovery_pending(id) {
                    let next = reopen()?;
                    if !pool.retire_for_refresh(id).await {
                        return None;
                    }
                    *pool = next;
                }
                on_started();
                pool.directory(id).await
            }
            Self::Authenticated(pool) => pool.refresh_directory(on_started).await,
        }
    }

    async fn register_tool(
        &self,
        registry: &mut ToolRegistry,
        id: &str,
        name: &str,
        schema: Value,
    ) -> Result<(), String> {
        let result = match self {
            Self::Public { pool, .. } => pool.register_https_tool(registry, id, name, schema).await,
            Self::Authenticated(pool) => pool.register_https_tool(registry, name, schema).await,
        };
        result.map_err(|error| match error.as_str() {
            "mcp_unavailable" | "mcp_tool_not_discovered" => error,
            _ => "mcp_registration_failed".into(),
        })
    }

    async fn disconnect(&mut self, id: &str) -> Result<(), McpRuntimeError> {
        match self {
            Self::Public { pool, reopen } => {
                let reopen = reopen.clone();
                let next = reopen().ok_or(McpRuntimeError::Unavailable)?;
                if !pool.close(id).await {
                    return Err(McpRuntimeError::Unavailable);
                }
                *self = Self::Public { pool: next, reopen };
            }
            Self::Authenticated(pool) => pool.disconnect().await.map_err(map_credential_error)?,
        }
        Ok(())
    }

    async fn switch_account(
        &mut self,
        account: String,
        partition: String,
    ) -> Result<(), McpRuntimeError> {
        match self {
            Self::Authenticated(pool) => pool
                .switch_account(account, partition)
                .await
                .map_err(map_credential_error),
            Self::Public { .. } => Err(McpRuntimeError::NotAuthenticated),
        }
    }

    async fn revoke(&mut self, id: &str) -> Result<(), McpRuntimeError> {
        match self {
            Self::Authenticated(pool) => pool.sign_out().await.map_err(map_credential_error),
            Self::Public { pool, .. } => pool
                .close(id)
                .await
                .then_some(())
                .ok_or(McpRuntimeError::Unavailable),
        }
    }

    async fn close(&self, id: &str) -> bool {
        match self {
            Self::Public { pool, .. } => pool.close(id).await,
            Self::Authenticated(pool) => pool.close().await,
        }
    }
}

/// A multi-service runtime for host-approved HTTPS MCP endpoints.
///
/// Registration permits connection only. Calls registered through this runtime
/// retain the ordinary PermissionService approval boundary.
pub struct McpRuntime {
    services: Mutex<BTreeMap<String, Service>>,
    closing: watch::Sender<bool>,
    shutdown: OnceCell<Result<(), McpRuntimeError>>,
}

impl Default for McpRuntime {
    fn default() -> Self {
        let (closing, _) = watch::channel(false);
        Self {
            services: Mutex::new(BTreeMap::new()),
            closing,
            shutdown: OnceCell::new(),
        }
    }
}

impl fmt::Debug for McpRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Ok(services) = self.services.lock() else {
            return f
                .debug_struct("McpRuntime")
                .field("closed", &true)
                .field("service_ids", &Vec::<String>::new())
                .finish();
        };
        f.debug_struct("McpRuntime")
            .field("closed", &*self.closing.borrow())
            .field("service_ids", &services.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl McpRuntime {
    /// Register a public HTTPS service after validating its binding.
    pub async fn register_public_https(
        &self,
        binding: HttpDirectoryBinding,
    ) -> Result<(), McpRuntimeError> {
        let id = binding.directory.local_id.clone();
        let validation_id = id.clone();
        let reopen: PublicFactory = Arc::new(move || {
            DirectoryPool::https([HttpDirectoryBinding {
                directory: binding.directory.clone(),
                endpoint: binding.endpoint.clone(),
            }])
        });
        self.register(id, move || {
            validate_id(&validation_id)?;
            Ok(Connection::Public {
                pool: reopen().ok_or(McpRuntimeError::InvalidBinding)?,
                reopen,
            })
        })
    }

    /// Register an account-bound HTTPS service after validating its binding.
    pub async fn register_authenticated_https(
        &self,
        binding: AuthenticatedHttpBinding,
    ) -> Result<(), McpRuntimeError> {
        let id = binding.directory.local_id.clone();
        self.register(id, move || {
            validate_id(&binding.directory.local_id)?;
            Ok(Connection::Authenticated(Box::new(
                DirectoryPool::authenticated_https(binding)
                    .ok_or(McpRuntimeError::InvalidBinding)?,
            )))
        })
    }

    /// Return registered service identifiers in stable sorted order.
    pub async fn service_ids(&self) -> Vec<String> {
        let Ok(services) = self.services.lock() else {
            return Vec::new();
        };
        if *self.closing.borrow() {
            Vec::new()
        } else {
            services.keys().cloned().collect()
        }
    }

    /// Return whether a service identifier is registered.
    pub async fn contains(&self, id: &str) -> bool {
        self.services
            .lock()
            .is_ok_and(|services| !*self.closing.borrow() && services.contains_key(id))
    }

    /// Discover a service's locally approved labels on demand.
    pub async fn directory(&self, id: &str) -> Option<Arc<[String]>> {
        let service = self.lookup(id).ok()?;
        let mut closing = self.closing.subscribe();
        let mut stopping = service.stopping.subscribe();
        tokio::select! {
            biased;
            _ = closing.wait_for(|closed| *closed) => None,
            _ = stopping.wait_for(|stopped| *stopped) => None,
            labels = async {
                let service = service.lock().await;
                if *self.closing.borrow() {
                    return None;
                }
                service.as_ref()?.directory(id).await
            } => labels,
        }
    }

    /// Discover the current online directory without changing existing snapshots.
    /// Authenticated bindings with a private cache also verify its persisted result.
    pub async fn refresh_directory(&self, id: &str) -> Result<Arc<[String]>, McpRuntimeError> {
        self.refresh_directory_for_job(id, || {}).await
    }

    pub(crate) async fn refresh_directory_for_job(
        &self,
        id: &str,
        on_started: impl FnOnce(),
    ) -> Result<Arc<[String]>, McpRuntimeError> {
        let service = self.lookup(id)?;
        let mut closing = self.closing.subscribe();
        let mut stopping = service.stopping.subscribe();
        tokio::select! {
            biased;
            _ = closing.wait_for(|closed| *closed) => Err(McpRuntimeError::Closed),
            _ = stopping.wait_for(|stopped| *stopped) => Err(McpRuntimeError::Unavailable),
            result = async {
                let mut connection = service.lock().await;
                if *self.closing.borrow() { return Err(McpRuntimeError::Closed); }
                if *service.stopping.borrow() { return Err(McpRuntimeError::Unavailable); }
                connection.as_mut().ok_or(McpRuntimeError::NotFound)?
                    .refresh_directory(id, on_started).await.ok_or(McpRuntimeError::Unavailable)
            } => result,
        }
    }

    /// Bind a discovered tool to the service connection; calls still require normal approval.
    pub async fn register_tool(
        &self,
        registry: &mut ToolRegistry,
        id: &str,
        name: &str,
        schema: Value,
    ) -> Result<(), String> {
        let service = self.lookup(id).map_err(|error| match error {
            McpRuntimeError::NotFound => "mcp_not_found",
            _ => "mcp_unavailable",
        })?;
        let mut closing = self.closing.subscribe();
        let mut stopping = service.stopping.subscribe();
        tokio::select! {
            biased;
            _ = closing.wait_for(|closed| *closed) => Err("mcp_unavailable".into()),
            _ = stopping.wait_for(|stopped| *stopped) => Err("mcp_unavailable".into()),
            result = async {
                let service = service.lock().await;
                if *self.closing.borrow() {
                    return Err("mcp_unavailable".into());
                }
                match service.as_ref() {
                    Some(connection) => connection.register_tool(registry, id, name, schema).await,
                    None => Err("mcp_unavailable".into()),
                }
            } => result,
        }
    }

    /// Disconnect a service while retaining its configuration, cache, and credentials.
    pub async fn disconnect(&self, id: &str) -> Result<(), McpRuntimeError> {
        let (_, mut connection) = self.connection(id).await?;
        connection
            .as_mut()
            .ok_or(McpRuntimeError::NotFound)?
            .disconnect(id)
            .await
    }

    /// Switch the account and private cache partition for an authenticated service.
    pub async fn switch_account(
        &self,
        id: &str,
        account: String,
        partition: String,
    ) -> Result<(), McpRuntimeError> {
        let (_, mut connection) = self.connection(id).await?;
        connection
            .as_mut()
            .ok_or(McpRuntimeError::NotFound)?
            .switch_account(account, partition)
            .await
    }

    /// Revoke a service and remove its registration.
    ///
    /// Authenticated services clear their current private partition and credential;
    /// public services are disconnected. remove has the same cleanup semantics.
    pub async fn revoke(&self, id: &str) -> Result<(), McpRuntimeError> {
        self.remove_inner(id).await
    }

    /// Remove a service, revoking credentials for authenticated bindings.
    pub async fn remove(&self, id: &str) -> Result<(), McpRuntimeError> {
        self.remove_inner(id).await
    }

    /// Stop all services, preserve saved credentials and caches, and reject later operations.
    pub async fn shutdown(&self) -> Result<(), McpRuntimeError> {
        *self
            .shutdown
            .get_or_init(|| async {
                let services = {
                    let services = self
                        .services
                        .lock()
                        .map_err(|_| McpRuntimeError::Unavailable)?;
                    self.closing.send_replace(true);
                    services
                        .iter()
                        .map(|(id, service)| (id.clone(), service.clone()))
                        .collect::<Vec<_>>()
                };
                let results = futures::future::join_all(services.into_iter().map(
                    |(id, service)| async move {
                        let mut connection = service.lock().await;
                        let clean = match connection.as_ref() {
                            Some(connection) => connection.close(&id).await,
                            None => true,
                        };
                        *connection = None;
                        clean
                    },
                ))
                .await;
                let clean = results.into_iter().all(|result| result);
                self.services
                    .lock()
                    .map_err(|_| McpRuntimeError::Unavailable)?
                    .clear();
                clean.then_some(()).ok_or(McpRuntimeError::Unavailable)
            })
            .await
    }

    fn register(
        &self,
        id: String,
        create: impl FnOnce() -> Result<Connection, McpRuntimeError>,
    ) -> Result<(), McpRuntimeError> {
        let mut services = self
            .services
            .lock()
            .map_err(|_| McpRuntimeError::Unavailable)?;
        if *self.closing.borrow() {
            return Err(McpRuntimeError::Closed);
        }
        if services.contains_key(&id) {
            return Err(McpRuntimeError::AlreadyRegistered);
        }
        let connection = create()?;
        services.insert(id, Arc::new(ServiceEntry::new(connection)));
        Ok(())
    }

    fn lookup(&self, id: &str) -> Result<Service, McpRuntimeError> {
        let services = self
            .services
            .lock()
            .map_err(|_| McpRuntimeError::Unavailable)?;
        if *self.closing.borrow() {
            return Err(McpRuntimeError::Closed);
        }
        services.get(id).cloned().ok_or(McpRuntimeError::NotFound)
    }

    async fn connection(
        &self,
        id: &str,
    ) -> Result<(Service, OwnedMutexGuard<Option<Connection>>), McpRuntimeError> {
        let service = self.lookup(id)?;
        let guard = service.connection.clone().lock_owned().await;
        if *self.closing.borrow() {
            return Err(McpRuntimeError::Closed);
        }
        Ok((service, guard))
    }

    async fn remove_inner(&self, id: &str) -> Result<(), McpRuntimeError> {
        let service = self.lookup(id)?;
        service.stopping.send_replace(true);
        let mut connection = service.lock().await;
        connection
            .as_mut()
            .ok_or(McpRuntimeError::NotFound)?
            .revoke(id)
            .await?;
        *connection = None;
        drop(connection);
        let mut services = self
            .services
            .lock()
            .map_err(|_| McpRuntimeError::Unavailable)?;
        if services
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, &service))
        {
            services.remove(id);
            return Ok(());
        }
        if *self.closing.borrow() {
            return Ok(());
        }
        Err(McpRuntimeError::NotFound)
    }
}

fn map_credential_error(error: McpCredentialError) -> McpRuntimeError {
    match error {
        McpCredentialError::InvalidBinding => McpRuntimeError::InvalidBinding,
        McpCredentialError::InvalidToken
        | McpCredentialError::Missing
        | McpCredentialError::Unavailable
        | McpCredentialError::Unsupported => McpRuntimeError::Unavailable,
    }
}

fn validate_id(id: &str) -> Result<(), McpRuntimeError> {
    keyring_service_name(id)
        .map(|_| ())
        .map_err(|_| McpRuntimeError::InvalidBinding)
}

#[cfg(test)]
mod lifecycle_tests;

#[cfg(test)]
mod refresh_tests;
