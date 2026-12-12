use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

use thalion_core::context::budget::TokenEstimator;
use thalion_core::provider::ChatRequest;
use thalion_core::store::{ExplicitMemory, MemoryScope};

use crate::interactive;

pub(super) const ID: &str = "z07-confirmed-memory";
pub(super) const DIRECT: &str = "z08-direct-memory";
pub(super) const REPLACEMENT: &str = "z09-memory-replacement";
pub(super) const INBOX: &str = "z10-memory-inbox";
pub(super) const BUDGET: &str = "z11-memory-budget";

pub(super) async fn prepare_recall(
    case: &str,
    runtime: &Path,
    workspace: &Path,
    session: &str,
    prompt: &str,
) -> anyhow::Result<String> {
    let home = runtime.to_owned();
    let folder = workspace.to_owned();
    let session = session.to_owned();
    let case = case.to_owned();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let now = SystemTime::UNIX_EPOCH.into();
        let mut store = ExplicitMemory::open_at(&home, &folder)?;
        let scope = MemoryScope::Workspace;
        let confirmed = "Use blue calendar headings.";
        match case.as_str() {
            REPLACEMENT => {
                let old = store.remember(scope, "Use coral calendar headings.", now)?;
                anyhow::ensure!(store.supersede(&session, old.id, &old.content, confirmed, now)?);
            }
            INBOX => {
                store.remember(scope, confirmed, now)?;
                store.seed_inbox_eval()?;
            }
            BUDGET => {
                for index in 0..5 {
                    store.remember(
                        scope,
                        &format!("calendar {index} {}", "龘麤鱻".repeat(50)),
                        now,
                    )?;
                }
            }
            _ => anyhow::bail!("Unknown memory recall fixture"),
        }
        Ok(())
    })
    .await??;
    Ok(interactive::recall(runtime, workspace, prompt).await?)
}

pub(super) async fn measure_budget(
    runtime: PathBuf,
    workspace: PathBuf,
    prompt: String,
    output: &Path,
    requests: &[ChatRequest],
) -> anyhow::Result<()> {
    let matches = tokio::task::spawn_blocking(move || {
        ExplicitMemory::open_at(&runtime, &workspace)?.recall(&prompt)
    })
    .await??;
    let environment = &requests
        .last()
        .ok_or_else(|| anyhow::anyhow!("Missing memory request"))?
        .dynamic_environment;
    let start = environment
        .find("<memory>")
        .ok_or_else(|| anyhow::anyhow!("Missing memory tail"))?;
    let estimator = TokenEstimator::new();
    let proof = serde_json::json!({
        "matched": matches.len(),
        "content_tokens": matches.iter().map(|item| estimator.count_text(&item.content)).sum::<u64>(),
        "injected_tokens": estimator.count_text(&environment[start..]),
    });
    std::fs::write(output.join("budget.json"), serde_json::to_vec(&proof)?)?;
    Ok(())
}

pub(super) async fn direct(
    home: &Path,
    workspace: &Path,
    prompt: &str,
    locale: &str,
) -> anyhow::Result<String> {
    for input in [
        "记住：我的密码是 synthetic-example？",
        "Remember: Use teal calendar headings.",
    ] {
        anyhow::ensure!(interactive::handle_memory(input, home, workspace, locale).await?);
    }
    Ok(interactive::recall(home, workspace, prompt).await?)
}

pub(super) async fn verify_scope(
    home: &Path,
    workspace: &Path,
    output: &Path,
    prompt: &str,
) -> anyhow::Result<()> {
    let other = home.join("other-workspace");
    std::fs::create_dir(&other)?;
    let other_workspace = interactive::recall(home, &other, prompt).await?;
    let unrelated = interactive::recall(home, workspace, "piano").await?;
    let active = {
        let home = home.to_owned();
        let workspace = workspace.to_owned();
        tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let mut store = ExplicitMemory::open_at(&home, &workspace)?;
            let rows = store.list_active()?;
            let [saved] = rows.as_slice() else {
                anyhow::bail!("Expected exactly one confirmed preference");
            };
            anyhow::ensure!(saved.scope == MemoryScope::Workspace);
            anyhow::ensure!(store.delete(saved.id)?);
            anyhow::ensure!(store.list_active()?.is_empty());
            Ok(rows.len())
        })
        .await??
    };
    let proof = serde_json::json!({
        "active": active,
        "other_workspace": other_workspace,
        "unrelated": unrelated,
        "after_delete": interactive::recall(home, workspace, prompt).await?,
    });
    std::fs::write(output.join("memory.json"), serde_json::to_vec(&proof)?)?;
    Ok(())
}

pub(super) async fn prepare(
    runtime: PathBuf,
    workspace: PathBuf,
    prompt: String,
) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let now = SystemTime::UNIX_EPOCH.into();
        let mut store = ExplicitMemory::open_at(&runtime, &workspace)?;
        let preference =
            store.remember(MemoryScope::Workspace, "Use orange report folders.", now)?;
        anyhow::ensure!(store.edit(preference.id, "Use blue report folders.", now)?);
        store.remember(
            MemoryScope::Global,
            "Schedule piano practice on Monday.",
            now,
        )?;
        drop(store);
        Ok(ExplicitMemory::open_at(&runtime, &workspace)?.recall_tail(&prompt)?)
    })
    .await?
}
