use std::{path::PathBuf, time::SystemTime};

use thalion_core::store::{ExplicitMemory, MemoryScope};

pub(super) const ID: &str = "z07-confirmed-memory";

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
