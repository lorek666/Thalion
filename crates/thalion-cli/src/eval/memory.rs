use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

use thalion_core::store::{ExplicitMemory, MemoryScope};

use crate::interactive;

pub(super) const ID: &str = "z07-confirmed-memory";
pub(super) const DIRECT: &str = "z08-direct-memory";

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
