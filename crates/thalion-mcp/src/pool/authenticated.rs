use super::*;
use crate::{
    AuthenticatedHttpBinding, McpCredentialError, keyring_service_name, mcp_account_partition,
};
use thalion_core::store::McpPrivateDirectoryCache;

/// One authenticated service. Switching retires its live connection before clearing
/// the old partition. Already registered tools remain bound to the retired worker.
pub struct AuthenticatedHttpPool {
    binding: AuthenticatedHttpBinding,
    pool: Arc<DirectoryPool>,
    https_only: bool,
    root_certificate: Option<Vec<u8>>,
}

impl AuthenticatedHttpPool {
    pub(crate) fn new(binding: AuthenticatedHttpBinding) -> Option<Self> {
        Self::build(binding, true)
    }

    fn build(binding: AuthenticatedHttpBinding, https_only: bool) -> Option<Self> {
        Self::build_with_root(binding, https_only, None)
    }

    fn build_with_root(
        binding: AuthenticatedHttpBinding,
        https_only: bool,
        root: Option<Vec<u8>>,
    ) -> Option<Self> {
        keyring_service_name(&binding.directory.local_id).ok()?;
        if mcp_account_partition(&binding.account).ok()?.as_str() != binding.account_partition {
            return None;
        }
        if binding
            .private_cache_home
            .as_ref()
            .is_some_and(|home| !home.is_absolute())
        {
            return None;
        }
        let endpoint = if https_only {
            crate::http::endpoint(&binding.endpoint)?
        } else {
            let endpoint = reqwest::Url::parse(&binding.endpoint).ok()?;
            if endpoint.scheme() != "http" || !endpoint.has_host() {
                return None;
            }
            endpoint
        };
        let mut pool = crate::http::create_pool_with_root(
            vec![(binding.directory.clone(), endpoint)],
            https_only,
            Some((binding.credentials.clone(), binding.account.clone())),
            root.clone(),
        )?;
        let cache_binding = binding.clone();
        pool.persist = Some(Arc::new(move |policy, labels| {
            let Some(home) = &cache_binding.private_cache_home else {
                return true;
            };
            McpPrivateDirectoryCache::open_at(home).is_ok_and(|mut cache| match labels {
                Some(labels) => {
                    let allowed: Vec<_> = policy
                        .known_tools
                        .iter()
                        .map(|name| qualified_label(&policy.local_id, name))
                        .collect();
                    cache
                        .save(
                            &policy.local_id,
                            &cache_binding.account_partition,
                            &policy.expected_version,
                            &allowed,
                            &labels,
                        )
                        .is_ok()
                }
                None => cache
                    .clear_partition(&policy.local_id, &cache_binding.account_partition)
                    .is_ok(),
            })
        }));
        Some(Self {
            binding,
            pool: Arc::new(pool),
            https_only,
            root_certificate: root,
        })
    }

    /// Return a private cold snapshot while the worker refreshes it for later reads.
    /// Missing credentials and a failed or retired connection never return a snapshot.
    pub async fn directory(&self) -> Option<Arc<[String]>> {
        let service = &self.binding.directory.local_id;
        let live = self.pool.slots.get(service)?.worker.get();
        let read_cache = match live {
            Some(Some(worker)) => matches!(*worker.snapshot.borrow(), DirectorySnapshot::Pending),
            Some(None) => return None,
            None => true,
        };
        let binding = self.binding.clone();
        let cached = tokio::task::spawn_blocking(move || {
            binding
                .credentials
                .load(&binding.directory.local_id, &binding.account)
                .ok()?;
            let cached = binding
                .private_cache_home
                .filter(|_| read_cache)
                .and_then(|home| {
                    let allowed: Vec<_> = binding
                        .directory
                        .known_tools
                        .iter()
                        .map(|name| qualified_label(&binding.directory.local_id, name))
                        .collect();
                    McpPrivateDirectoryCache::open_read_only_at(&home)
                        .ok()?
                        .load(
                            &binding.directory.local_id,
                            &binding.account_partition,
                            &binding.directory.expected_version,
                            &allowed,
                        )
                        .ok()
                        .flatten()
                });
            Some(cached)
        })
        .await
        .ok()??;
        // Starting the slot already drives discovery on its own thread.
        let worker = self.pool.worker(service)?;
        if let Some(labels) = cached
            && matches!(*worker.snapshot.borrow(), DirectorySnapshot::Pending)
        {
            return Some(labels.into());
        }
        let labels = worker.directory().await;
        if labels.is_none() && matches!(*worker.snapshot.borrow(), DirectorySnapshot::Rejected) {
            let mut finished = worker.finished.clone();
            drop(finished.wait_for(Option::is_some).await);
        }
        labels
    }

    #[cfg(test)]
    fn fixture(binding: AuthenticatedHttpBinding) -> Option<Self> {
        Self::build(binding, false)
    }

    #[cfg(test)]
    fn fixture_https(binding: AuthenticatedHttpBinding, root: Vec<u8>) -> Option<Self> {
        Self::build_with_root(binding, true, Some(root))
    }

    /// Register a live, locally discovered tool; normal PermissionService approvals apply.
    pub async fn register_https_tool(
        &self,
        registry: &mut ToolRegistry,
        remote_name: &str,
        schema: Value,
    ) -> Result<(), String> {
        self.pool
            .register_https_tool(
                registry,
                &self.binding.directory.local_id,
                remote_name,
                schema,
            )
            .await
    }

    /// Close the old account, erase its cache, then lazily bind the new account.
    pub async fn switch_account(
        &mut self,
        account: String,
        partition: String,
    ) -> Result<(), McpCredentialError> {
        if account != self.binding.account && partition == self.binding.account_partition {
            return Err(McpCredentialError::InvalidBinding);
        }
        let mut binding = self.binding.clone();
        binding.account = account;
        binding.account_partition = partition;
        let next = Self::build_with_root(binding, self.https_only, self.root_certificate.clone())
            .ok_or(McpCredentialError::InvalidBinding)?;
        self.retire(false).await?;
        *self = next;
        Ok(())
    }

    /// Close the connection, erase its private cache, and delete this account's credential.
    pub async fn sign_out(&mut self) -> Result<(), McpCredentialError> {
        self.retire(true).await
    }

    async fn retire(&self, delete: bool) -> Result<(), McpCredentialError> {
        let clean = self.pool.close(&self.binding.directory.local_id).await;
        let binding = self.binding.clone();
        let result = tokio::task::spawn_blocking(move || {
            let cache = match binding.private_cache_home {
                Some(home) => McpPrivateDirectoryCache::open_at(&home)
                    .and_then(|cache| {
                        cache.clear_partition(
                            &binding.directory.local_id,
                            &binding.account_partition,
                        )
                    })
                    .map_err(|_| McpCredentialError::Unavailable),
                None => Ok(()),
            };
            let credential = if delete {
                binding
                    .credentials
                    .delete(&binding.directory.local_id, &binding.account)
            } else {
                Ok(())
            };
            cache.and(credential)
        })
        .await
        .map_err(|_| McpCredentialError::Unavailable)?;
        result.and(if clean {
            Ok(())
        } else {
            Err(McpCredentialError::Unavailable)
        })
    }
}

#[cfg(test)]
mod tests;
