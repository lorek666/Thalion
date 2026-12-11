//! The writer has no ambient authority and cannot replace a destination.
use cap_std::fs::{Dir, File, Metadata, OpenOptions};
use std::{
    ffi::OsStr,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path},
};
use ulid::Ulid;

use super::{DiagnosticArchive, DiagnosticError as E};
use crate::permission::is_sensitive_path;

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
        same_file: impl Fn(&Metadata, &Metadata) -> bool,
        confirm_parent: impl FnOnce() -> bool,
    ) -> Result<(), E> {
        save(
            parent,
            basename,
            &self.0,
            same_file,
            |f, data| f.write_all(data),
            confirm_parent,
        )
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

fn save(
    parent: &Dir,
    basename: &OsStr,
    payload: &[u8],
    same_file: impl Fn(&Metadata, &Metadata) -> bool,
    prepare: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    confirm: impl FnOnce() -> bool,
) -> Result<(), E> {
    if !acceptable(basename) {
        return Err(E::InvalidDestination);
    }
    match parent.symlink_metadata(basename) {
        Ok(_) => return Err(E::DestinationExists),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(_) => return Err(E::SaveFailed),
    }
    let stage = format!(".thalion-diagnostics-{}.tmp", Ulid::generate());
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    cap_std::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = parent
        .open_with(&stage, &options)
        .map_err(|_| E::SaveFailed)?;
    let same_entry = |name: &OsStr, written: &File| -> io::Result<bool> {
        let named = parent.symlink_metadata(name)?;
        let Ok(actual) = written.metadata() else {
            return Ok(false);
        };
        Ok(named.is_file() && actual.is_file() && same_file(&actual, &named))
    };
    let published = (|| {
        let mut checked = vec![0; payload.len()];
        prepare(&mut file, payload)
            .and_then(|()| file.sync_all())
            .and_then(|()| file.seek(SeekFrom::Start(0)))
            .and_then(|_| file.read_exact(&mut checked))
            .map_err(|_| E::SaveFailed)?;
        if checked != payload
            || file.metadata().map_err(|_| E::SaveFailed)?.len() != payload.len() as u64
        {
            return Err(E::SaveFailed);
        }
        if !confirm() {
            return Err(E::InvalidDestination);
        }
        if !same_entry(OsStr::new(&stage), &file).unwrap_or(false) {
            return Err(E::SaveFailed);
        }
        parent.hard_link(&stage, parent, basename).map_err(|err| {
            if err.kind() == io::ErrorKind::AlreadyExists {
                E::DestinationExists
            } else {
                E::PublicationUncertain
            }
        })?;
        if !same_entry(basename, &file).unwrap_or(false) {
            return Err(E::PublicationUncertain);
        }
        Ok(())
    })();
    // Never remove a destination or a stage name that no longer refers to our file.
    let removed = match same_entry(OsStr::new(&stage), &file) {
        Ok(true) => parent.remove_file(&stage).is_ok(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        _ => false,
    };
    if !removed {
        return match published {
            Ok(()) => Err(E::SavedWithCleanupIssue),
            Err(E::PublicationUncertain) => published,
            Err(_) => Err(E::CleanupFailed),
        };
    }
    if published.is_ok() {
        #[cfg(unix)]
        parent
            .open(".")
            .and_then(|dir| dir.sync_all())
            .map_err(|_| E::SavedWithCleanupIssue)?;
    }
    published
}

#[cfg(test)]
mod tests;
