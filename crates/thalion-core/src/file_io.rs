//! Durable helpers for replacing regular files without exposing partial bytes.

use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::path::Path;

/// Replace a file using a synchronized temporary file in the same directory.
pub fn write_atomically(
    target: &Path,
    bytes: &[u8],
    permissions: Option<Permissions>,
) -> io::Result<()> {
    write_atomic_with(target, bytes, permissions, true, |file, bytes| {
        file.write_all(bytes)
    })
}

/// Create a file atomically while refusing to replace a concurrent creation.
pub fn create_atomically(
    target: &Path,
    bytes: &[u8],
    permissions: Option<Permissions>,
) -> io::Result<()> {
    write_atomic_with(target, bytes, permissions, false, |file, bytes| {
        file.write_all(bytes)
    })
}

/// Stream a new file into place without replacing an existing path.
pub fn copy_atomically_noclobber_from<R: Read>(
    target: &Path,
    mut reader: R,
    permissions: Option<Permissions>,
) -> io::Result<()> {
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| io::Error::other("target has no parent directory"))?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".thalion-move-")
        .tempfile_in(parent)?;
    io::copy(&mut reader, &mut temporary)?;
    if let Some(permissions) = permissions {
        fs::set_permissions(temporary.path(), permissions)?;
    }
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(target)
        .map_err(|persist_error| persist_error.error)?;
    Ok(())
}

fn write_atomic_with<F>(
    target: &Path,
    bytes: &[u8],
    permissions: Option<Permissions>,
    replace_existing: bool,
    write_bytes: F,
) -> io::Result<()>
where
    F: FnOnce(&mut File, &[u8]) -> io::Result<()>,
{
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| io::Error::other("target has no parent directory"))?;
    let file_name = target
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| "file".into());
    let prefix = format!(".{file_name}.thalion-tmp-");
    let mut temporary = tempfile::Builder::new()
        .prefix(&prefix)
        .tempfile_in(parent)?;

    write_bytes(temporary.as_file_mut(), bytes)?;
    if let Some(permissions) = permissions {
        fs::set_permissions(temporary.path(), permissions)?;
    }
    temporary.as_file().sync_all()?;
    if replace_existing {
        temporary
            .persist(target)
            .map_err(|persist_error| persist_error.error)?;
    } else {
        temporary
            .persist_noclobber(target)
            .map_err(|persist_error| persist_error.error)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    #[test]
    fn failed_temporary_write_keeps_the_original_file_intact() {
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("stable.txt");
        fs::write(&target, b"original bytes").unwrap();

        let result =
            super::write_atomic_with(&target, b"replacement bytes", None, true, |file, bytes| {
                use std::io::Write;

                file.write_all(&bytes[..3])?;
                Err(std::io::Error::other("injected write failure"))
            });

        assert!(result.is_err());
        assert_eq!(fs::read(target).unwrap(), b"original bytes");
        assert_eq!(fs::read_dir(workspace.path()).unwrap().count(), 1);
    }

    #[test]
    fn atomic_create_does_not_replace_a_file_created_at_the_same_path() {
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("created.txt");
        fs::write(&target, b"concurrent file").unwrap();

        let result = super::create_atomically(&target, b"tool output", None);

        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(target).unwrap(), b"concurrent file");
    }
}
