use std::path::{Path, PathBuf};

use thalion_core::store::PublicMcpDirectoryCache;

use crate::{DirectoryBinding, received::qualified_label};

pub(crate) async fn load(home: PathBuf, binding: DirectoryBinding) -> Option<Vec<String>> {
    tokio::task::spawn_blocking(move || {
        let cache = PublicMcpDirectoryCache::open_read_only_at(&home).ok()?;
        let names = cache
            .load(
                &binding.local_id,
                &binding.expected_version,
                &binding.known_tools,
            )
            .ok()??;
        Some(
            names
                .into_iter()
                .map(|name| qualified_label(&binding.local_id, &name))
                .collect(),
        )
    })
    .await
    .ok()?
}

pub(crate) fn save(home: &Path, binding: &DirectoryBinding, labels: &[String]) {
    let prefix = qualified_label(&binding.local_id, "");
    let names: Option<Vec<_>> = labels
        .iter()
        .map(|label| label.strip_prefix(&prefix).map(str::to_owned))
        .collect();
    if let (Some(names), Ok(mut cache)) = (names, PublicMcpDirectoryCache::open_at(home)) {
        let _ = cache.save(
            &binding.local_id,
            &binding.expected_version,
            &binding.known_tools,
            &names,
        );
    }
}

pub(crate) async fn remove(home: PathBuf, local_id: String) -> bool {
    tokio::task::spawn_blocking(move || {
        PublicMcpDirectoryCache::open_at(&home).is_ok_and(|cache| cache.remove(&local_id).is_ok())
    })
    .await
    .unwrap_or(false)
}
