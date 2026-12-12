use std::io::Read;
use std::path::Path;

use cap_fs_ext::MetadataExt;
use cap_std::fs::Dir;
use thalion_core::permission::is_sensitive_path;
use thalion_core::prompt::layout::MAX_PROJECT_MEMORY_BYTES;
use thalion_core::store::sensitive_memory;
use thalion_core::tool::ToolCtx;

use super::open_regular;

#[derive(Default)]
pub struct ProjectMemory {
    pub text: String,
    pub truncated: bool,
}

pub async fn load_project_memory(ctx: &ToolCtx) -> ProjectMemory {
    let root = ctx.workspace_dir.clone();
    let path = ctx.workspace.clone();
    tokio::task::spawn_blocking(move || read_project(&root, &path))
        .await
        .unwrap_or_default()
}

fn read_project(root: &Dir, workspace: &Path) -> ProjectMemory {
    ["THALION.md", "AGENTS.md"]
        .into_iter()
        .find_map(|name| read_file(root, workspace, Path::new(name)))
        .unwrap_or_default()
}

fn read_file(root: &Dir, workspace: &Path, name: &Path) -> Option<ProjectMemory> {
    if is_sensitive_path(&workspace.join(name)) {
        return None;
    }
    let file = open_regular(root, name).ok()?;
    if file.metadata().ok()?.nlink() != 1 {
        return None;
    }
    let mut bytes = Vec::with_capacity(MAX_PROJECT_MEMORY_BYTES + 1);
    file.take((MAX_PROJECT_MEMORY_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let truncated = bytes.len() > MAX_PROJECT_MEMORY_BYTES;
    bytes.truncate(MAX_PROJECT_MEMORY_BYTES);
    if let Err(error) = std::str::from_utf8(&bytes) {
        if !truncated || error.error_len().is_some() {
            return None;
        }
        bytes.truncate(error.valid_up_to());
    }
    let text = String::from_utf8(bytes).ok()?;
    if text.contains('\0') || sensitive_memory(&text, workspace) {
        return None;
    }
    Some(ProjectMemory { text, truncated })
}

#[cfg(test)]
mod tests;
