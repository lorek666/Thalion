use std::io;
use std::path::Path;

use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::fs::{Dir, DirBuilder, Metadata, OpenOptions};
use thalion_core::tool::{EffectTarget, FileSnapshot, snapshot_reader};

use super::{WorkspaceFs, modified_time};

pub(super) const STAGED_ENTRY: &str = "entry";

#[derive(Debug)]
pub(super) enum MoveFailure {
    Unchanged(io::Error),
    Partial {
        message: String,
        targets: Vec<EffectTarget>,
    },
}

impl From<io::Error> for MoveFailure {
    fn from(error: io::Error) -> Self {
        Self::Unchanged(error)
    }
}

fn create_staging(parent: &Dir, name: &Path) -> io::Result<Dir> {
    #[cfg(unix)]
    let builder = {
        use cap_std::fs::DirBuilderExt;
        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = DirBuilder::new();
    parent.create_dir_with(name, &builder)?;
    parent.open_dir_nofollow(name)
}

// Some removable volumes do not implement hard links. Check in the private
// directory while the original still occupies its public name.
fn check_hard_link_support(stage: &Dir) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    drop(stage.open_with("probe", &options)?);
    let linked = stage.hard_link("probe", stage, "probe-link");
    if linked.is_ok() {
        stage.remove_file("probe-link")?;
    }
    stage.remove_file("probe")?;
    linked
}

fn validate_staged(stage: &Dir, original: &Metadata, expected: &FileSnapshot) -> io::Result<()> {
    if !stage.symlink_metadata(STAGED_ENTRY)?.is_file() {
        return Err(io::Error::other("source is no longer a regular file"));
    }
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    let file = stage.open_with(STAGED_ENTRY, &options)?;
    let metadata = file.metadata()?;
    if metadata.dev() != original.dev() || metadata.ino() != original.ino() {
        return Err(io::Error::other("source was replaced during move"));
    }
    if snapshot_reader(file, modified_time(&metadata), |_| {})? != *expected {
        return Err(io::Error::other("source changed during move"));
    }
    Ok(())
}

fn target(path: &Path, before: Option<&str>, after: Option<&str>) -> EffectTarget {
    EffectTarget {
        path: path.to_owned(),
        before_sha256: before.map(str::to_owned),
        after_sha256: after.map(str::to_owned),
    }
}

// Release only our private entry, never a public source or destination. If the
// original name is occupied, leave both entries intact and report the staging path.
fn restore_on_failure(
    stage: &Dir,
    staged_path: &Path,
    source_parent: &Dir,
    source_name: &Path,
    failure: io::Error,
    known_hash: Option<&str>,
) -> MoveFailure {
    let restored = stage.hard_link(STAGED_ENTRY, source_parent, source_name);
    let cleanup = restored.and_then(|()| stage.remove_file(STAGED_ENTRY));
    match cleanup {
        Ok(()) => MoveFailure::Unchanged(failure),
        Err(error) => MoveFailure::Partial {
            message: format!(
                "{failure}; recovery entry retained at {}: {error}",
                staged_path.display()
            ),
            targets: vec![target(staged_path, None, known_hash)],
        },
    }
}

pub(super) fn move_preserving_permissions(
    workspace: &WorkspaceFs<'_>,
    from: &Path,
    to: &Path,
    original: &Metadata,
    expected: &FileSnapshot,
    staging_path: &Path,
) -> Result<(), MoveFailure> {
    // Deleting a hard link to a read-only file can fail on Windows. Do not
    // clear the attribute shared by every link or hide the original in staging.
    #[cfg(windows)]
    if original.permissions().readonly() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "cannot move a read-only Windows file without changing its attributes",
        )
        .into());
    }
    let (source_parent, source_name) = workspace.parent_and_name(from)?;
    let (destination_parent, destination_name) = workspace.parent_and_name(to)?;
    if !source_parent.symlink_metadata(&source_name)?.is_file() {
        return Err(io::Error::other("source is no longer a regular file").into());
    }
    if source_parent.dir_metadata()?.dev() != destination_parent.dir_metadata()?.dev() {
        return Err(io::Error::new(
            io::ErrorKind::CrossesDevices,
            "cross-volume move cannot preserve file metadata",
        )
        .into());
    }
    let staging_name = staging_path
        .file_name()
        .ok_or_else(|| io::Error::other("missing staging directory name"))?;
    let stage = create_staging(&source_parent, Path::new(staging_name))?;
    let staged_path = staging_path.join(STAGED_ENTRY);
    // Capture the actual directory entry first. A writer can recreate the public
    // source name at any time after this rename; it is never unlinked by us.
    let result = (|| {
        check_hard_link_support(&stage)?;
        source_parent.rename(&source_name, &stage, STAGED_ENTRY)?;
        let checked = validate_staged(&stage, original, expected);
        let known_hash = checked.is_ok().then_some(expected.sha256.as_str());
        let published = checked
            .and_then(|()| stage.hard_link(STAGED_ENTRY, &destination_parent, &destination_name));
        if let Err(failure) = published {
            return Err(restore_on_failure(
                &stage,
                &staged_path,
                &source_parent,
                &source_name,
                failure,
                known_hash,
            ));
        }
        stage
            .remove_file(STAGED_ENTRY)
            .map_err(|error| MoveFailure::Partial {
                message: format!(
                    "destination published; recovery entry retained at {}: {error}",
                    staged_path.display()
                ),
                targets: vec![
                    target(from, Some(&expected.sha256), None),
                    target(to, None, Some(&expected.sha256)),
                    target(&staged_path, None, Some(&expected.sha256)),
                ],
            })
    })();
    if matches!(result, Err(MoveFailure::Partial { .. })) {
        return result;
    }
    if let Err(error) = stage.remove_open_dir() {
        let mut targets = vec![target(staging_path, None, None)];
        let message = match result {
            Ok(()) => {
                targets.push(target(from, Some(&expected.sha256), None));
                targets.push(target(to, None, Some(&expected.sha256)));
                "destination published".to_owned()
            }
            Err(failure) => format!("move failed: {failure:?}"),
        };
        return Err(MoveFailure::Partial {
            message: format!(
                "{message}; could not remove staging directory {}: {error}",
                staging_path.display()
            ),
            targets,
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_std::ambient_authority;

    #[test]
    fn occupied_destination_restores_the_original_and_cleans_the_stage() {
        let workspace = tempfile::tempdir().unwrap();
        let root_path = workspace.path().canonicalize().unwrap();
        let root = Dir::open_ambient_dir(&root_path, ambient_authority()).unwrap();
        root.write("source", b"original").unwrap();
        root.write("target", b"existing destination").unwrap();
        let file = root.open("source").unwrap();
        let metadata = file.metadata().unwrap();
        let snapshot = snapshot_reader(file, modified_time(&metadata), |_| {}).unwrap();
        let workspace_fs = WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };
        let failure = move_preserving_permissions(
            &workspace_fs,
            &root_path.join("source"),
            &root_path.join("target"),
            &metadata,
            &snapshot,
            &root_path.join("private"),
        )
        .unwrap_err();
        assert!(
            matches!(failure, MoveFailure::Unchanged(error) if error.kind() == io::ErrorKind::AlreadyExists)
        );
        assert_eq!(root.read("target").unwrap(), b"existing destination");
        assert_eq!(root.read("source").unwrap(), b"original");
        assert_eq!(
            root.symlink_metadata("private").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[cfg(windows)]
    #[test]
    fn read_only_windows_source_stays_at_its_original_name() {
        let workspace = tempfile::tempdir().unwrap();
        let root_path = workspace.path().canonicalize().unwrap();
        let root = Dir::open_ambient_dir(&root_path, ambient_authority()).unwrap();
        root.write("source", b"read only").unwrap();
        let source_path = root_path.join("source");
        let mut permissions = std::fs::metadata(&source_path).unwrap().permissions();
        let previous_permissions = permissions.clone();
        permissions.set_readonly(true);
        std::fs::set_permissions(&source_path, permissions).unwrap();
        let file = root.open("source").unwrap();
        let metadata = file.metadata().unwrap();
        let snapshot = snapshot_reader(file, modified_time(&metadata), |_| {}).unwrap();
        let workspace_fs = WorkspaceFs {
            root: &root,
            root_path: &root_path,
        };
        let failure = move_preserving_permissions(
            &workspace_fs,
            &root_path.join("source"),
            &root_path.join("target"),
            &metadata,
            &snapshot,
            &root_path.join("private"),
        )
        .unwrap_err();
        assert!(
            matches!(failure, MoveFailure::Unchanged(error) if error.kind() == io::ErrorKind::PermissionDenied)
        );
        assert!(root.metadata("source").unwrap().permissions().readonly());
        assert_eq!(root.read("source").unwrap(), b"read only");
        assert_eq!(root.entries().unwrap().count(), 1);
        std::fs::set_permissions(&source_path, previous_permissions).unwrap();
    }

    #[test]
    fn recovery_keeps_a_recreated_source_and_the_staged_original() {
        let workspace = tempfile::tempdir().unwrap();
        let parent = Dir::open_ambient_dir(workspace.path(), ambient_authority()).unwrap();
        let stage = create_staging(&parent, Path::new("private")).unwrap();
        stage.write(STAGED_ENTRY, b"original").unwrap();
        parent.write("source.txt", b"recreated").unwrap();
        let staged_path = workspace.path().join("private").join(STAGED_ENTRY);
        let known_hash = thalion_core::tool::sha256_hex(b"original");
        let failure = restore_on_failure(
            &stage,
            &staged_path,
            &parent,
            Path::new("source.txt"),
            io::Error::other("destination exists"),
            Some(&known_hash),
        );
        assert_eq!(parent.read("source.txt").unwrap(), b"recreated");
        assert_eq!(stage.read(STAGED_ENTRY).unwrap(), b"original");
        assert!(
            matches!(failure, MoveFailure::Partial { targets, message } if targets[0] == target(&staged_path, None, Some(&known_hash)) && message.contains(&staged_path.display().to_string()))
        );
    }
}
