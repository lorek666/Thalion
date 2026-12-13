use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cap_fs_ext::{DirExt, MetadataExt};
use cap_std::ambient_authority;
use cap_std::fs::Dir;
use thalion_core::permission::{is_sensitive_path, normalize_path};
use thalion_core::tool::CheckpointError;

use crate::FileCheckpointStore;

mod diagnostics;
pub use diagnostics::PreparedWorkspaceDiagnostic;

/// The directory explicitly chosen in the native picker, held without starting a task.
pub struct SelectedWorkspace {
    home: PathBuf,
    home_dir: Dir,
    path: PathBuf,
    dir: Dir,
}

impl SelectedWorkspace {
    /// Bind an existing directory. Selection alone neither enumerates files nor runs recovery.
    pub fn select(home: &Path, selected: &Path) -> io::Result<Self> {
        if !home.is_absolute() || !selected.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "absolute directory required",
            ));
        }
        let path = normalize_path(selected, selected).ok_or_else(unavailable)?;
        let home = normalize_path(home, home).ok_or_else(unavailable)?;
        if path.parent().is_none()
            || path.starts_with(&home)
            || home.starts_with(&path)
            || is_sensitive_path(selected)
            || is_sensitive_path(&path)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "choose a separate working folder",
            ));
        }
        let folder = open_normalized(&path)?;
        let profile = open_normalized(&home)?;
        if folder.ancestors.contains(&identity(&profile.dir)?)
            || profile.ancestors.contains(&identity(&folder.dir)?)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "working folder overlaps application data",
            ));
        }
        Ok(Self {
            home,
            home_dir: profile.dir,
            path,
            dir: folder.dir,
        })
    }

    /// Canonical native path for local display. Never reconstitute authority from its display text.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The host-selected application directory bound to this workspace.
    pub fn application_home(&self) -> &Path {
        &self.home
    }

    /// Verify that both host-selected directories are still at their bound locations.
    pub fn verify_location(&self) -> io::Result<()> {
        same_directory(&self.home_dir, &self.home)?;
        same_directory(&self.dir, &self.path)
    }

    /// Open the recovery store only when the application actually starts work in this folder.
    pub fn open_checkpoints(&self) -> Result<Arc<FileCheckpointStore>, CheckpointError> {
        self.verify_location()?;
        FileCheckpointStore::open_bound(&self.home, self.path.clone(), self.dir.try_clone()?)
            .map(Arc::new)
    }
}

fn unavailable() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "working folder is no longer available",
    )
}

struct OpenedDirectory {
    dir: Dir,
    ancestors: Vec<(u64, u64)>,
}

fn identity(dir: &Dir) -> io::Result<(u64, u64)> {
    let metadata = dir.dir_metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

fn open_normalized(path: &Path) -> io::Result<OpenedDirectory> {
    let mut chain: Vec<_> = path.ancestors().collect();
    let root = chain.pop().ok_or_else(unavailable)?;
    let mut current = Dir::open_ambient_dir(root, ambient_authority())?;
    let mut ancestors = vec![identity(&current)?];
    for child in chain.into_iter().rev() {
        current = current.open_dir_nofollow(child.file_name().ok_or_else(unavailable)?)?;
        ancestors.push(identity(&current)?);
    }
    Ok(OpenedDirectory {
        dir: current,
        ancestors,
    })
}

pub(crate) fn same_directory(dir: &Dir, path: &Path) -> io::Result<()> {
    if identity(dir)? == identity(&open_normalized(path)?.dir)? {
        Ok(())
    } else {
        Err(unavailable())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod diagnostics_tests;
