use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use serde::Serialize;
use tauri::State;
use thalion_core::store::{
    McpCredentialStore, McpPrivateDirectoryCache, mcp_account_partition, validate_mcp_account,
};
use thalion_providers::mcp_credentials::McpKeyringCredentialStore;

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
    _endpoint: String,
    requires_auth: bool,
}
#[derive(Default)]
struct CatalogState {
    custom: BTreeMap<String, CustomService>,
    enabled: BTreeSet<String>,
    accounts: BTreeMap<String, String>,
    busy: BTreeSet<String>,
}

/// Host-owned authorization state. No service URL, account, or credential is projected to the WebView.
pub struct McpStoreHost {
    home: PathBuf,
    credentials: Arc<dyn McpCredentialStore>,
    state: Arc<Mutex<CatalogState>>,
    revoke_gate: Arc<tokio::sync::Mutex<()>>,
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
            revoke_gate: Arc::default(),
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

    pub fn toggle(&self, id: &str, enabled: bool) -> Result<(), &'static str> {
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        if state.busy.contains(id) {
            return Err("busy");
        }
        if !known_service(id, &state) {
            return Err("not_found");
        }
        if enabled {
            state.enabled.insert(id.to_owned());
        } else {
            state.enabled.remove(id);
        }
        Ok(())
    }

    /// Called only by a future host-owned OAuth completion path, never by the WebView.
    pub fn bind_account(&self, id: &str, account: &str) -> Result<(), &'static str> {
        validate_mcp_account(account).map_err(|_| "invalid_account")?;
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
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
                _endpoint: endpoint.to_owned(),
                requires_auth,
            },
        );
        Ok(())
    }

    pub async fn revoke(&self, id: &str) -> Result<(), &'static str> {
        self.retire(id, false).await
    }

    pub async fn remove_custom(&self, id: &str) -> Result<(), &'static str> {
        self.retire(id, true).await
    }

    async fn retire(&self, id: &str, remove: bool) -> Result<(), &'static str> {
        let gate = self.revoke_gate.clone().lock_owned().await;
        let account = {
            let mut state = self.state.lock().map_err(|_| "unavailable")?;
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
            state.accounts.get(id).cloned()
        };
        let state = self.state.clone();
        let home = self.home.clone();
        let credentials = self.credentials.clone();
        let operation_id = id.to_owned();
        let worker_id = operation_id.clone();
        let busy = BusyGuard {
            state: state.clone(),
            id: operation_id.clone(),
        };
        tauri::async_runtime::spawn(async move {
            let _gate = gate;
            let result = if let Some(account) = account {
                tauri::async_runtime::spawn_blocking(move || {
                    if !home.is_absolute() {
                        return Err("unavailable");
                    }
                    validate_mcp_account(&account).map_err(|_| "unavailable")?;
                    let partition = mcp_account_partition(&account).map_err(|_| "unavailable")?;
                    McpPrivateDirectoryCache::open_at(&home)
                        .and_then(|cache| cache.clear_partition(&worker_id, &partition))
                        .map_err(|_| "unavailable")?;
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
        if let Ok(mut state) = self.state.lock() {
            state.enabled.clear();
        }
    }
}

struct BusyGuard {
    state: Arc<Mutex<CatalogState>>,
    id: String,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        state.busy.remove(&self.id);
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
    if raw.is_empty()
        || raw.len() > 2048
        || raw.contains('\\')
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return false;
    }
    let Ok(url) = tauri::Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "https"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return public_ip(ip);
    }
    let host = host.to_ascii_lowercase().trim_end_matches('.').to_owned();
    host.contains('.')
        && host != "localhost"
        && ![".localhost", ".local", ".internal"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.as_bytes()[0].is_ascii_alphanumeric()
                && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(address) => {
            let octets = address.octets();
            !address.is_private()
                && !address.is_loopback()
                && !address.is_link_local()
                && !address.is_unspecified()
                && !address.is_broadcast()
                && octets[0] != 0
                && octets[0] < 224
                && !(octets[0] == 100 && (64..=127).contains(&octets[1]))
                && !(octets[0] == 192 && (octets[1] == 0 || octets[1] == 88 && octets[2] == 99))
                && !(octets[0] == 198
                    && (octets[1] == 18 || octets[1] == 19 || octets[1] == 51 && octets[2] == 100))
                && !(octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
        }
        IpAddr::V6(address) => {
            if let Some(mapped) = address.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(mapped));
            }
            address.segments()[0] & 0xe000 == 0x2000
                && !address.is_loopback()
                && !address.is_unspecified()
                && !address.is_unique_local()
                && !address.is_unicast_link_local()
                && !address.is_multicast()
                && !(address.segments()[0] == 0x2001 && address.segments()[1] <= 0x01ff)
                && !(address.segments()[0] == 0x2001 && address.segments()[1] == 0x0db8)
                && address.segments()[0] != 0x2002
        }
    }
}

#[tauri::command]
pub(crate) fn list_mcp_store(
    host: State<'_, McpStoreHost>,
) -> Result<Vec<McpServiceView>, &'static str> {
    host.list()
}

#[tauri::command]
pub(crate) fn toggle_mcp_service(
    host: State<'_, McpStoreHost>,
    id: String,
    enabled: bool,
) -> Result<(), &'static str> {
    host.toggle(&id, enabled)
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
