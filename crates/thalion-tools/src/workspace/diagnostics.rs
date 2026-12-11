use std::{ffi::OsStr, path::Path};

use cap_fs_ext::MetadataExt;
use cap_std::fs::Dir;
use thalion_core::{
    diagnostics::{DiagnosticArchive, DiagnosticError},
    permission::is_sensitive_path,
};

use super::{SelectedWorkspace, same_directory};

impl SelectedWorkspace {
    /// Check that the native picker returned a direct child of the still-bound local workspace.
    pub fn validate_diagnostics_destination(&self, selected: &Path) -> Result<(), DiagnosticError> {
        self.diagnostics_basename(selected).map(|_| ())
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
            || confirm_publication() && self.validate_diagnostics_destination(selected).is_ok(),
        )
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
            || same_directory(&self.dir, &self.path).is_err()
            || same_directory(&self.home_dir, &self.home).is_err()
        {
            return Err(invalid);
        }
        require_local_volume(&self.dir)?;
        Ok(basename)
    }
}

#[cfg(target_os = "macos")]
fn require_local_volume(dir: &Dir) -> Result<(), DiagnosticError> {
    use nix::{mount::MntFlags, sys::statfs::fstatfs};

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

#[cfg(not(target_os = "macos"))]
fn require_local_volume(_dir: &Dir) -> Result<(), DiagnosticError> {
    Err(DiagnosticError::UnsupportedPlatform)
}
