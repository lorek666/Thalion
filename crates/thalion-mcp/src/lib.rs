//! MCP discovery and approved calls over host-bound transports.
//!
//! The application owns service selection, authentication and transport setup.
//! A directory response contains display labels and conveys no tool permissions.

pub mod auth;
mod calls;
mod connected;
mod http;
mod oauth;
mod pool;
mod received;
mod restart;
mod runtime;
mod runtime_refresh;
mod stdio;
mod stdio_cache;
mod stdio_pool;
mod stdio_refresh;

pub use auth::{
    McpCredentialError, McpCredentialStore, McpSecretToken, keyring_service_name,
    mcp_account_partition, validate_mcp_account,
};
pub use connected::DirectoryBinding;
pub use http::{AuthenticatedHttpBinding, HttpDirectoryBinding, is_public_https_endpoint};
pub use oauth::{
    OAuthAuthorizationCode, OAuthCodeVerifier, OAuthError, OAuthLoopbackListener, OAuthPkce,
    OAuthState, OAuthTokenResponse, exchange_authorization_code, refresh_access_token,
};
pub use pool::{AuthenticatedHttpPool, DirectoryPool};
pub use received::{DirectoryUpdate, ReceivedDirectory};
pub use restart::{ProcessAttempt, ProcessRestart, RestartStatus};
pub use runtime::{McpRuntime, McpRuntimeError};
pub use runtime_refresh::McpRuntimeRefreshJob;
pub use stdio::{StdioLaunch, StdioPipes, StdioProcess};
pub use stdio_pool::{StdioDirectoryPool, StdioDirectoryView};
pub use stdio_refresh::PublicMcpRefreshJob;
