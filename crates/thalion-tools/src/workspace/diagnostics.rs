use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use cap_fs_ext::MetadataExt;
use cap_std::fs::Dir;
use thalion_core::{
    diagnostics::{DiagnosticArchive, DiagnosticError, DiagnosticPublication, PreparedDiagnostic},
    permission::is_sensitive_path,
};

use super::{SelectedWorkspace, same_directory};

/// A staged diagnostic archive bound to the original native workspace and selection.
#[must_use]
pub struct PreparedWorkspaceDiagnostic {
    workspace: Arc<SelectedWorkspace>,
    selected: PathBuf,
    prepared: PreparedDiagnostic,
}

impl PreparedWorkspaceDiagnostic {
    /// Publish once while the desktop holds the active authorization lease.
    pub fn publish(self, confirm: impl FnOnce() -> bool) -> DiagnosticPublication {
        self.prepared
            .publish(|| confirm() && self.workspace.diagnostics_basename(&self.selected).is_ok())
    }
}

impl SelectedWorkspace {
    /// The bound local directory used to initialize the native diagnostics picker.
    pub fn diagnostics_directory(&self) -> Result<&Path, DiagnosticError> {
        if same_directory(&self.dir, &self.path).is_err()
            || same_directory(&self.home_dir, &self.home).is_err()
        {
            return Err(DiagnosticError::InvalidDestination);
        }
        require_local_volume(&self.dir, &self.path)?;
        Ok(&self.path)
    }

    /// Check that the native picker named a vacant direct child of the still-bound local workspace.
    pub fn validate_diagnostics_destination(&self, selected: &Path) -> Result<(), DiagnosticError> {
        let basename = self.diagnostics_basename(selected)?;
        match self.dir.symlink_metadata(basename) {
            Ok(_) => Err(DiagnosticError::DestinationExists),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(DiagnosticError::SaveFailed),
        }
    }

    /// Publish one new archive at the native picker's exact selection. The host must keep
    /// its document and one-time authorization lease held until this method returns.
    pub fn save_diagnostics(
        &self,
        archive: &DiagnosticArchive,
        selected: &Path,
        confirm_publication: impl FnOnce() -> bool,
    ) -> Result<(), DiagnosticError> {
        let basename = self.diagnostics_basename(selected)?;
        archive.save_new(
            &self.dir,
            basename,
            |opened, named| opened.dev() == named.dev() && opened.ino() == named.ino(),
            || confirm_publication() && self.diagnostics_basename(selected).is_ok(),
        )
    }

    /// Stage one archive in the confirmed workspace for later authorized publication.
    pub fn prepare_diagnostics(
        self: Arc<Self>,
        archive: &DiagnosticArchive,
        selected: PathBuf,
    ) -> Result<PreparedWorkspaceDiagnostic, DiagnosticError> {
        let basename = self.diagnostics_basename(&selected)?;
        let prepared = archive.prepare_new(&self.dir, basename, |opened, named| {
            opened.dev() == named.dev() && opened.ino() == named.ino()
        })?;
        Ok(PreparedWorkspaceDiagnostic {
            workspace: self,
            selected,
            prepared,
        })
    }

    fn diagnostics_basename<'a>(&self, selected: &'a Path) -> Result<&'a OsStr, DiagnosticError> {
        let invalid = DiagnosticError::InvalidDestination;
        let parent = selected.parent().ok_or(invalid)?;
        let basename = selected.file_name().ok_or(invalid)?;
        if !selected.is_absolute()
            || is_sensitive_path(selected)
            || selected.as_os_str() != parent.join(basename).as_os_str()
            || !DiagnosticArchive::accepts_filename(basename)
            || parent.as_os_str() != self.path.as_os_str()
        {
            return Err(invalid);
        }
        self.diagnostics_directory()?;
        Ok(basename)
    }
}

#[cfg(target_os = "macos")]
fn require_local_volume(dir: &Dir, path: &Path) -> Result<(), DiagnosticError> {
    use nix::{mount::MntFlags, sys::statfs::fstatfs};

    if path.ancestors().any(|ancestor| {
        ancestor.file_name().is_some_and(|name| {
            name.eq_ignore_ascii_case("CloudStorage")
                || name.eq_ignore_ascii_case("Mobile Documents")
        }) && ancestor
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name.eq_ignore_ascii_case("Library"))
    }) {
        return Err(DiagnosticError::InvalidDestination);
    }
    let filesystem = fstatfs(dir).map_err(|_| DiagnosticError::InvalidDestination)?;
    if filesystem.flags().contains(MntFlags::MNT_LOCAL)
        && !filesystem.flags().contains(MntFlags::MNT_RDONLY)
        && matches!(filesystem.filesystem_type_name(), "apfs" | "hfs")
    {
        Ok(())
    } else {
        Err(DiagnosticError::InvalidDestination)
    }
}

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
fn require_local_volume(dir: &Dir, _path: &Path) -> Result<(), DiagnosticError> {
    linux::require_local_volume(dir)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn require_local_volume(_dir: &Dir, _path: &Path) -> Result<(), DiagnosticError> {
    Err(DiagnosticError::UnsupportedPlatform)
}
