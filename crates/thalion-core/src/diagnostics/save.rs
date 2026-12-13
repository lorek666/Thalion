//! The writer has no ambient authority and cannot replace a destination.
use cap_std::fs::{Dir, File, Metadata, OpenOptions};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path},
};
use ulid::Ulid;

use super::{DiagnosticArchive, DiagnosticError as E};
use crate::permission::is_sensitive_path;

type SameFile = fn(&Metadata, &Metadata) -> bool;

impl DiagnosticArchive {
    /// Whether a native filename can be used for a new diagnostic ZIP.
    pub fn accepts_filename(leaf: &OsStr) -> bool {
        acceptable(leaf)
    }

    /// Save exactly one new .zip leaf in the already bound local workspace.
    /// The native caller must hold the active single-use lease and verify that
    /// the picker chose this same directory and leaf; do not create a Dir from
    /// frontend data. `same_file` must compare native file identity, not paths or
    /// timestamps; only the staging file and its directory entry are compared.
    /// `confirm_parent` revalidates the bound local directory and selection
    /// immediately before publication while the host holds its native lease.
    pub fn save_new(
        &self,
        parent: &Dir,
        basename: &OsStr,
        same_file: SameFile,
        confirm_parent: impl FnOnce() -> bool,
    ) -> Result<(), E> {
        self.prepare_new(parent, basename, same_file)?
            .publish(confirm_parent)
            .finish()
    }

    /// Stage and sync one archive on a blocking worker in the already confirmed directory.
    /// The caller must revalidate the one-time authorization before publishing.
    pub fn prepare_new(
        &self,
        parent: &Dir,
        basename: &OsStr,
        same_file: SameFile,
    ) -> Result<PreparedDiagnostic, E> {
        prepare(parent, basename, &self.0, same_file, Write::write_all)
    }
}

fn acceptable(leaf: &OsStr) -> bool {
    let path = Path::new(leaf);
    let mut parts = path.components();
    if !matches!(parts.next(),Some(Component::Normal(n)) if n==leaf)
        || parts.next().is_some()
        || is_sensitive_path(path)
    {
        return false;
    }
    let Some(name) = leaf.to_str() else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".zip") else {
        return false;
    };
    if name.len() > 200
        || !stem.starts_with(char::is_alphanumeric)
        || stem.ends_with([' ', '.'])
        || !stem
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
    {
        return false;
    }
    let base = stem
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL"].contains(&base.as_str()) {
        return false;
    }
    !["COM", "LPT"].into_iter().any(|prefix| {
        base.strip_prefix(prefix).is_some_and(|n| {
            n.len() == 1 && matches!(n.as_bytes()[0], b'1'..=b'9') || matches!(n, "¹" | "²" | "³")
        })
    })
}

#[cfg(test)]
fn save(
    parent: &Dir,
    basename: &OsStr,
    payload: &[u8],
    same_file: SameFile,
    write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    confirm: impl FnOnce() -> bool,
) -> Result<(), E> {
    prepare(parent, basename, payload, same_file, write)?
        .publish(confirm)
        .finish()
}

fn prepare(
    parent: &Dir,
    basename: &OsStr,
    payload: &[u8],
    same_file: SameFile,
    write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
) -> Result<PreparedDiagnostic, E> {
    if !acceptable(basename) {
        return Err(E::InvalidDestination);
    }
    match parent.symlink_metadata(basename) {
        Ok(_) => return Err(E::DestinationExists),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(_) => return Err(E::SaveFailed),
    }
    let name = OsString::from(format!(".thalion-diagnostics-{}.tmp", Ulid::generate()));
    let parent = parent.try_clone().map_err(|_| E::SaveFailed)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    cap_std::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = parent
        .open_with(&name, &options)
        .map_err(|_| E::SaveFailed)?;
    let mut stage = Stage {
        parent,
        name,
        file,
        same_file,
        cleanup_pending: true,
    };
    let ready = (|| {
        let file = &mut stage.file;
        let mut checked = vec![0; payload.len()];
        write(file, payload)
            .and_then(|()| file.sync_all())
            .and_then(|()| file.seek(SeekFrom::Start(0)))
            .and_then(|_| file.read_exact(&mut checked))
            .map_err(|_| E::SaveFailed)?;
        if checked != payload
            || file.metadata().map_err(|_| E::SaveFailed)?.len() != payload.len() as u64
        {
            return Err(E::SaveFailed);
        }
        Ok(())
    })();
    if let Err(error) = ready {
        return Err(if stage.cleanup() {
            error
        } else {
            E::CleanupFailed
        });
    }
    Ok(PreparedDiagnostic {
        stage,
        basename: basename.to_owned(),
    })
}

struct Stage {
    parent: Dir,
    name: OsString,
    file: File,
    same_file: SameFile,
    cleanup_pending: bool,
}

impl Stage {
    fn same_entry(&self, name: &OsStr) -> io::Result<bool> {
        let named = self.parent.symlink_metadata(name)?;
        let Ok(actual) = self.file.metadata() else {
            return Ok(false);
        };
        Ok(named.is_file() && actual.is_file() && (self.same_file)(&actual, &named))
    }

    fn cleanup(&mut self) -> bool {
        self.cleanup_pending = false;
        match self.same_entry(&self.name) {
            Ok(true) => self.parent.remove_file(&self.name).is_ok(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => true,
            _ => false,
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if self.cleanup_pending {
            self.cleanup();
        }
    }
}

/// One staged, synchronized archive anchored to the directory selected by the user.
#[must_use]
pub struct PreparedDiagnostic {
    stage: Stage,
    basename: OsString,
}

impl PreparedDiagnostic {
    /// Check the live authorization and attempt one atomic, non-replacing publication.
    /// Hold the host's authorization lease for the duration of this call.
    pub fn publish(self, confirm: impl FnOnce() -> bool) -> DiagnosticPublication {
        let result = if confirm() {
            self.link()
        } else {
            Err(E::InvalidDestination)
        };
        DiagnosticPublication {
            stage: self.stage,
            result,
        }
    }

    fn link(&self) -> Result<(), E> {
        if !self.stage.same_entry(&self.stage.name).unwrap_or(false) {
            return Err(E::SaveFailed);
        }
        let parent = &self.stage.parent;
        parent
            .hard_link(&self.stage.name, parent, &self.basename)
            .map_err(|err| {
                if err.kind() == io::ErrorKind::AlreadyExists {
                    E::DestinationExists
                } else {
                    E::PublicationUncertain
                }
            })?;
        if !self.stage.same_entry(&self.basename).unwrap_or(false) {
            return Err(E::PublicationUncertain);
        }
        Ok(())
    }
}

/// Publication result awaiting cleanup and directory synchronization.
#[must_use]
pub struct DiagnosticPublication {
    stage: Stage,
    result: Result<(), E>,
}

impl DiagnosticPublication {
    /// Finish cleanup and durability checks on a blocking worker.
    pub fn finish(mut self) -> Result<(), E> {
        if !self.stage.cleanup() {
            return match self.result {
                Ok(()) => Err(E::SavedWithCleanupIssue),
                Err(E::PublicationUncertain) => self.result,
                Err(_) => Err(E::CleanupFailed),
            };
        }
        #[cfg(unix)]
        if self.result.is_ok() {
            self.stage
                .parent
                .open(".")
                .and_then(|dir| dir.sync_all())
                .map_err(|_| E::SavedWithCleanupIssue)?;
        }
        self.result
    }
}

#[cfg(test)]
mod tests;
