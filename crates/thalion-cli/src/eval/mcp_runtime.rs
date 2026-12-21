//! Offline Eval for MCP runtime registration, lifecycle, and private cache isolation.

use std::{
    collections::BTreeMap,
    fs,
    num::NonZeroUsize,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context, ensure};
use serde_json::json;
use thalion_core::store::{
    McpCredentialError, McpCredentialStore, McpPrivateDirectoryCache, McpSecretToken,
    mcp_account_partition,
};
use thalion_mcp::{
    AuthenticatedHttpBinding, DirectoryBinding, HttpDirectoryBinding, McpRuntime, McpRuntimeError,
    is_public_https_endpoint,
};
use thalion_tools::ToolRegistry;

pub(super) const ID: &str = "z19-mcp-runtime";
const VERSION: &str = "1";
const MAIL_A: &str = "account-a";
const MAIL_B: &str = "account-b";
const DOCS_ACCOUNT: &str = "account-docs";
const ENDPOINT: &str = "https://8.8.8.8/mcp";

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

fn directory(local_id: &str, names: &[&str]) -> anyhow::Result<DirectoryBinding> {
    Ok(DirectoryBinding {
        local_id: local_id.into(),
        expected_version: VERSION.into(),
        known_tools: names.iter().map(|name| (*name).into()).collect(),
        page_limit: NonZeroUsize::new(8).context("page limit is zero")?,
        cursor_bytes: NonZeroUsize::new(1024).context("cursor limit is zero")?,
        frame_bytes: NonZeroUsize::new(16 * 1024).context("frame limit is zero")?,
    })
}

fn labels(service: &str, names: &[&str]) -> Vec<String> {
    names
        .iter()
        .map(|name| format!("{service}__{name}"))
        .collect()
}

fn account_token(account: &str) -> anyhow::Result<McpSecretToken> {
    McpSecretToken::new(format!("fixture-mcp-runtime-{account}-token"))
        .context("synthetic token rejected")
}

fn authenticated(
    id: &str,
    account: &str,
    home: &Path,
    credentials: Arc<Credentials>,
    names: &[&str],
) -> anyhow::Result<AuthenticatedHttpBinding> {
    Ok(AuthenticatedHttpBinding {
        directory: directory(id, names)?,
        endpoint: ENDPOINT.into(),
        account: account.into(),
        account_partition: mcp_account_partition(account)?,
        credentials,
        private_cache_home: Some(home.to_path_buf()),
    })
}

fn public(id: &str, names: &[&str]) -> anyhow::Result<HttpDirectoryBinding> {
    Ok(HttpDirectoryBinding {
        directory: directory(id, names)?,
        endpoint: ENDPOINT.into(),
    })
}

fn error_code(error: McpRuntimeError) -> &'static str {
    match error {
        McpRuntimeError::Closed => "closed",
        McpRuntimeError::AlreadyRegistered => "already_registered",
        McpRuntimeError::NotFound => "not_found",
        McpRuntimeError::InvalidBinding => "invalid_binding",
        McpRuntimeError::NotAuthenticated => "not_authenticated",
        McpRuntimeError::Unavailable => "unavailable",
    }
}

fn read_partition(
    home: &Path,
    service: &str,
    account: &str,
    allowed: &[String],
) -> anyhow::Result<Option<Vec<String>>> {
    let partition = mcp_account_partition(account)?;
    let cache = McpPrivateDirectoryCache::open_read_only_at(home)?;
    Ok(cache.load(service, &partition, VERSION, allowed)?)
}

fn save_partition(
    cache: &mut McpPrivateDirectoryCache,
    service: &str,
    account: &str,
    allowed: &[String],
) -> anyhow::Result<()> {
    let partition = mcp_account_partition(account)?;
    cache.save(service, &partition, VERSION, allowed, allowed)?;
    Ok(())
}

pub(super) async fn run(home: &Path, output: &Path) -> anyhow::Result<()> {
    tracing::debug!("z19_mcp_runtime_start");
    let home = crate::cli::canonicalize_path(home)
        .context("MCP runtime profile could not be normalized")?;
    ensure!(home.is_absolute(), "MCP runtime profile must be absolute");
    let credentials = Arc::new(Credentials::default());
    let mail_names = ["calendar", "inbox"];
    let mail_labels_a = labels("mail", &["calendar"]);
    let mail_labels_b = labels("mail", &mail_names);
    let docs_names = ["search"];
    let docs_labels = labels("docs", &docs_names);

    let rejected = [
        ("http", "http://8.8.8.8/mcp"),
        ("loopback_v4", "https://127.0.0.1/mcp"),
        ("loopback_v6", "https://[::1]/mcp"),
        ("private_v4", "https://10.0.0.1/mcp"),
        ("private_192", "https://192.168.1.1/mcp"),
        ("link_local", "https://169.254.169.254/mcp"),
        ("userinfo", "https://user:pass@public.example/mcp"),
    ];
    ensure!(is_public_https_endpoint(ENDPOINT));
    let endpoint_policy = json!({
        "accepted_public": is_public_https_endpoint(ENDPOINT),
        "rejected": rejected.iter().map(|(name, endpoint)| (*name, !is_public_https_endpoint(endpoint))).collect::<BTreeMap<_, _>>(),
    });
    ensure!(
        endpoint_policy["rejected"]
            .as_object()
            .is_some_and(|values| values.values().all(|value| value == true))
    );

    let mail_a = account_token(MAIL_A)?;
    let mail_b = account_token(MAIL_B)?;
    let docs_token = account_token(DOCS_ACCOUNT)?;
    credentials.save("mail", MAIL_A, &mail_a)?;
    credentials.save("mail", MAIL_B, &mail_b)?;
    credentials.save("docs", DOCS_ACCOUNT, &docs_token)?;
    {
        let mut cache = McpPrivateDirectoryCache::open_at(&home)?;
        save_partition(&mut cache, "mail", MAIL_A, &mail_labels_a)?;
        save_partition(&mut cache, "mail", MAIL_B, &mail_labels_b)?;
        save_partition(&mut cache, "docs", DOCS_ACCOUNT, &docs_labels)?;
    }

    let runtime = McpRuntime::default();
    let mail_binding = authenticated("mail", MAIL_A, &home, credentials.clone(), &mail_names)?;
    let docs_binding = authenticated(
        "docs",
        DOCS_ACCOUNT,
        &home,
        credentials.clone(),
        &docs_names,
    )?;
    let public_binding = public("public-ref", &["status"])?;
    runtime.register_authenticated_https(mail_binding).await?;
    runtime.register_authenticated_https(docs_binding).await?;
    runtime.register_public_https(public_binding).await?;
    let duplicate_error = runtime
        .register_public_https(public("public-ref", &["status"])?)
        .await
        .err()
        .map(error_code)
        .unwrap_or_default();
    ensure!(duplicate_error == "already_registered");
    let debug = format!("{runtime:?}");
    let debug_redacted = !debug.contains(ENDPOINT)
        && !debug.contains(MAIL_A)
        && !debug.contains(MAIL_B)
        && !debug.contains(DOCS_ACCOUNT)
        && !debug.contains(mail_a.expose())
        && !debug.contains(mail_b.expose())
        && !debug.contains(docs_token.expose());
    ensure!(debug_redacted);
    let service_ids_initial = runtime.service_ids().await;
    let contains_initial = json!({
        "docs": runtime.contains("docs").await,
        "mail": runtime.contains("mail").await,
        "public-ref": runtime.contains("public-ref").await,
        "missing": runtime.contains("missing").await,
    });
    ensure!(service_ids_initial == ["docs", "mail", "public-ref"]);

    let mut registry = ToolRegistry::default();
    let unknown_tool_error = runtime
        .register_tool(&mut registry, "missing", "status", json!({}))
        .await
        .err()
        .unwrap_or_default();
    ensure!(unknown_tool_error == "mcp_not_found");

    runtime.disconnect("mail").await?;
    let cache_mail_account_a = read_partition(&home, "mail", MAIL_A, &mail_labels_a)?;
    let disconnect_preserved = cache_mail_account_a == Some(mail_labels_a.clone())
        && credentials.load("mail", MAIL_A).is_ok();
    ensure!(disconnect_preserved);

    runtime
        .switch_account("mail", MAIL_B.into(), mcp_account_partition(MAIL_B)?)
        .await?;
    let old_partition_cleared = read_partition(&home, "mail", MAIL_A, &mail_labels_a)?.is_none();
    let cache_mail_account_b = read_partition(&home, "mail", MAIL_B, &mail_labels_b)?;
    let new_partition_retained = cache_mail_account_b == Some(mail_labels_b.clone());
    let docs_partition_retained =
        read_partition(&home, "docs", DOCS_ACCOUNT, &docs_labels)? == Some(docs_labels.clone());
    ensure!(old_partition_cleared && new_partition_retained && docs_partition_retained);

    // Deleting a missing credential succeeds, so check the original values before revocation.
    let other_credentials_intact = || {
        credentials.load("mail", MAIL_A).as_ref() == Ok(&mail_a)
            && credentials.load("docs", DOCS_ACCOUNT).as_ref() == Ok(&docs_token)
    };
    let credentials_preserved =
        other_credentials_intact() && credentials.load("mail", MAIL_B).as_ref() == Ok(&mail_b);
    ensure!(
        credentials_preserved,
        "MCP account switch changed credentials"
    );

    runtime.revoke("mail").await?;
    let other_credentials_preserved = other_credentials_intact();
    let mail_partition_cleared = read_partition(&home, "mail", MAIL_B, &mail_labels_b)?.is_none();
    let credential_deleted = matches!(
        credentials.load("mail", MAIL_B),
        Err(McpCredentialError::Missing)
    );
    let mail_removed = !runtime.contains("mail").await;
    let remove_after_revoke = runtime
        .remove("mail")
        .await
        .err()
        .map(error_code)
        .unwrap_or_default();
    let docs_partition_retained_after_revoke =
        read_partition(&home, "docs", DOCS_ACCOUNT, &docs_labels)? == Some(docs_labels.clone());
    ensure!(
        mail_partition_cleared
            && credential_deleted
            && other_credentials_preserved
            && mail_removed
            && remove_after_revoke == "not_found"
            && docs_partition_retained_after_revoke
    );

    runtime.remove("public-ref").await?;
    let remove_public = json!({
        "ok": true,
        "public_removed": !runtime.contains("public-ref").await,
    });
    ensure!(remove_public["public_removed"] == true);

    runtime.shutdown().await?;
    let shutdown = json!({
        "service_ids": runtime.service_ids().await,
        "register": runtime.register_public_https(public("after-shutdown", &["status"])?)
            .await.err().map(error_code).unwrap_or_default(),
        "disconnect": runtime.disconnect("docs").await.err().map(error_code).unwrap_or_default(),
        "switch_account": runtime.switch_account("docs", DOCS_ACCOUNT.into(), mcp_account_partition(DOCS_ACCOUNT)?).await.err().map(error_code).unwrap_or_default(),
        "revoke": runtime.revoke("docs").await.err().map(error_code).unwrap_or_default(),
        "remove": runtime.remove("docs").await.err().map(error_code).unwrap_or_default(),
    });
    ensure!(shutdown["service_ids"] == json!([]));
    ensure!(
        shutdown["register"] == "closed"
            && shutdown["disconnect"] == "closed"
            && shutdown["switch_account"] == "closed"
            && shutdown["revoke"] == "closed"
            && shutdown["remove"] == "closed"
    );
    let final_docs = read_partition(&home, "docs", DOCS_ACCOUNT, &docs_labels)?;
    ensure!(final_docs == Some(docs_labels));
    ensure!(credentials.load("docs", DOCS_ACCOUNT).is_ok());

    fs::write(
        output.join("mcp-runtime.json"),
        serde_json::to_vec_pretty(&json!({
            "endpoint_policy": endpoint_policy,
            "duplicate_error": duplicate_error,
            "debug_redacted": debug_redacted,
            "service_ids_initial": service_ids_initial,
            "contains_initial": contains_initial,
            "cache_mail_account_a": cache_mail_account_a,
            "unknown_tool_error": unknown_tool_error,
            "disconnect_preserved": disconnect_preserved,
            "switch_account": {
                "credentials_preserved": credentials_preserved,
                "old_partition_cleared": old_partition_cleared,
                "new_partition_retained": new_partition_retained,
                "docs_partition_retained": docs_partition_retained,
                "cache_mail_account_b": cache_mail_account_b,
            },
            "revoke": {
                "mail_partition_cleared": mail_partition_cleared,
                "credential_deleted": credential_deleted,
                "other_credentials_preserved": other_credentials_preserved,
                "docs_partition_retained": docs_partition_retained_after_revoke,
                "mail_removed": mail_removed,
                "remove_after_revoke": remove_after_revoke,
            },
            "remove_public": remove_public,
            "shutdown": shutdown,
            "cache_db": "runtime/mcp-private-directory-v1.db",
            "network_discovery_skipped": true,
        }))?,
    )?;
    Ok(())
}
