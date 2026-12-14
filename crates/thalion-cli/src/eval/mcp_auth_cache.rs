//! Offline Eval for credential redaction and account-private MCP directory cleanup.
use std::{collections::BTreeMap, fs, path::PathBuf, sync::Mutex};

use anyhow::{Context, ensure};
use thalion_core::store::{
    McpCredentialError, McpCredentialStore, McpPrivateDirectoryCache, McpSecretToken,
    keyring_service_name, mcp_account_partition,
};
use thalion_core::{
    permission::{CallOrigin, Decision, DefaultPermissionService, PermissionService, UserAnswer},
    provider::ToolCall,
    tool::{AccessKind, AccessRequest},
};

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

pub(super) const ID: &str = "z15-mcp-auth-cache";

pub(super) async fn run(home: PathBuf, output: PathBuf) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        ensure!(
            home.is_absolute(),
            "MCP cache Eval needs an absolute profile"
        );
        let workspace = fs::canonicalize(&home)?;
        let credentials = Credentials::default();
        let account = "eval-account-a";
        let token = McpSecretToken::new(["sk-test-", "mcp-oauth-eval-account-a"].concat())?;
        ensure!(keyring_service_name("office")? == "thalion/mcp/office");
        let debug = format!("{token:?}");
        ensure!(!debug.contains(token.expose()) && !token.to_string().contains(token.expose()));
        credentials.save("office", account, &token)?;

        let partition_a = mcp_account_partition(account)?;
        let partition_b = mcp_account_partition("eval-account-b")?;
        let permission = DefaultPermissionService::new();
        let origin = CallOrigin {
            session_id: "mcp-auth-cache-eval",
            task_id: "account-switch-retry",
            workspace: &workspace,
        };
        let request = AccessRequest {
            kind: AccessKind::Network,
            paths: Vec::new(),
            argv: None,
        };
        let first_call = ToolCall {
            id: "mcp-attempt-1".into(),
            name: "office__calendar".into(),
            args: serde_json::json!({}),
            provider_state: None,
        };
        let first_decision = permission.decide(&origin, &first_call, "schema", &request);
        let approval_digest = match first_decision {
            Decision::AskUser {
                approval_digest, ..
            } => approval_digest,
            other => anyhow::bail!("first MCP network call did not ask for approval: {other:?}"),
        };
        permission.record_answer(
            &origin,
            &first_call.id,
            &approval_digest,
            UserAnswer::ApprovedForSession,
        );
        let retry_call = ToolCall {
            id: "mcp-attempt-2".into(),
            ..first_call
        };
        let retry_reasked = matches!(
            permission.decide(&origin, &retry_call, "schema", &request),
            Decision::AskUser { .. }
        );
        ensure!(
            retry_reasked,
            "retried MCP network call reused an old approval"
        );
        let allowed = ["office__calendar".to_owned()];
        let mut cache = McpPrivateDirectoryCache::open_at(&home)?;
        cache.save("office", &partition_a, "1", &allowed, &allowed)?;
        let isolated = cache.load("office", &partition_b, "1", &allowed)?.is_none();
        ensure!(cache.load("office", &partition_a, "1", &allowed)? == Some(allowed.to_vec()));
        let retained = ["office__availability".to_owned()];
        cache.save("office", &partition_b, "1", &retained, &retained)?;
        drop(cache);
        // This isolated Eval profile has no other writers. Keep both synthetic
        // rows for the independent checker before exercising the real deletion.
        fs::copy(
            home.join("mcp-private-directory-v1.db"),
            output.join("mcp-before-clear.db"),
        )?;
        let cache = McpPrivateDirectoryCache::open_at(&home)?;
        cache.clear_partition("office", &partition_a)?;
        ensure!(cache.load("office", &partition_b, "1", &retained)? == Some(retained.to_vec()));
        let cleared = cache.load("office", &partition_a, "1", &allowed)?.is_none();
        drop(cache);
        credentials.delete("office", account)?;
        let deleted = matches!(
            credentials.load("office", account),
            Err(McpCredentialError::Missing)
        );
        let bytes = fs::read(home.join("mcp-private-directory-v1.db"))?;
        let token_absent = !bytes
            .windows(token.expose().len())
            .any(|window| window == token.expose().as_bytes());
        ensure!(isolated && cleared && deleted && token_absent);
        let proof = serde_json::json!({
            "token_redacted": true,
            "account_partition_isolated": isolated,
            "cache_cleared": cleared,
            "credential_deleted": deleted,
            "token_absent_from_cache": token_absent,
            "retry_reasked": retry_reasked
        });
        fs::write(
            output.join("mcp_auth_cache.json"),
            serde_json::to_vec(&proof)?,
        )?;
        Ok(())
    })
    .await
    .context("MCP credential and cache Eval task failed")?
}
