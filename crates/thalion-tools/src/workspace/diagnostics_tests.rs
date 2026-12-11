use std::fs;

use thalion_core::diagnostics::{DiagnosticArchive, DiagnosticError, DiagnosticSnapshot};

use super::SelectedWorkspace;

#[test]
fn diagnostic_save_is_bound_to_the_selected_directory_and_exact_new_leaf() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let home = root.join("profile");
    let folder = root.join("working");
    let nested = folder.join("nested");
    let alias = root.join("alias");
    fs::create_dir(&home).unwrap();
    fs::create_dir_all(&nested).unwrap();
    std::os::unix::fs::symlink(&folder, &alias).unwrap();
    let workspace = SelectedWorkspace::select(&home, &folder).unwrap();
    let archive = DiagnosticArchive::build(DiagnosticSnapshot::default()).unwrap();
    let target = folder.join("diagnostics.zip");
    for invalid in [
        root.join("outside.zip"),
        nested.join("nested.zip"),
        alias.join("diagnostics.zip"),
        folder.join("diagnostics.txt"),
        target.join("."),
    ] {
        assert_eq!(
            workspace.validate_diagnostics_destination(&invalid),
            Err(DiagnosticError::InvalidDestination)
        );
        assert_eq!(
            workspace.save_diagnostics(&archive, &invalid, || true),
            Err(DiagnosticError::InvalidDestination)
        );
        assert!(!invalid.exists());
    }
    assert_eq!(
        workspace.save_diagnostics(&archive, &target, || false),
        Err(DiagnosticError::InvalidDestination)
    );
    assert!(!target.exists());
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);

    workspace
        .save_diagnostics(&archive, &target, || true)
        .unwrap();
    let original = fs::read(&target).unwrap();
    assert_eq!(original.get(..4), Some(b"PK\x03\x04".as_slice()));
    assert_eq!(
        workspace.save_diagnostics(&archive, &target, || true),
        Err(DiagnosticError::DestinationExists)
    );
    assert_eq!(fs::read(&target).unwrap(), original);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
}

#[test]
fn diagnostic_save_does_not_publish_to_a_replaced_working_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let home = root.join("profile");
    let folder = root.join("working");
    let moved = root.join("moved");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&folder).unwrap();
    let workspace = SelectedWorkspace::select(&home, &folder).unwrap();
    let archive = DiagnosticArchive::build(DiagnosticSnapshot::default()).unwrap();
    let result = workspace.save_diagnostics(&archive, &folder.join("diagnostics.zip"), || {
        fs::rename(&folder, &moved).unwrap();
        fs::create_dir(&folder).unwrap();
        true
    });
    assert_eq!(result, Err(DiagnosticError::InvalidDestination));
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&moved).unwrap().count(), 0);
}

#[test]
fn diagnostics_preflight_checks_the_new_leaf_without_building_an_archive() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let home = root.join("profile");
    let folder = root.join("working");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&folder).unwrap();
    let workspace = SelectedWorkspace::select(&home, &folder).unwrap();
    let file = folder.join("existing.zip");
    let directory = folder.join("directory.zip");
    let alias = folder.join("alias.zip");
    let vacant = folder.join("vacant.zip");
    fs::write(&file, b"keep the existing file").unwrap();
    fs::create_dir(&directory).unwrap();
    std::os::unix::fs::symlink(&vacant, &alias).unwrap();

    for destination in [&file, &directory, &alias] {
        assert_eq!(
            workspace.validate_diagnostics_destination(destination),
            Err(DiagnosticError::DestinationExists)
        );
    }
    assert_eq!(workspace.validate_diagnostics_destination(&vacant), Ok(()));
    assert_eq!(fs::read(&file).unwrap(), b"keep the existing file");
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 3);

    let archive = DiagnosticArchive::build(DiagnosticSnapshot::default()).unwrap();
    assert_eq!(
        workspace.save_diagnostics(&archive, &vacant, || {
            fs::write(&vacant, b"appeared after preflight").unwrap();
            true
        }),
        Err(DiagnosticError::DestinationExists)
    );
    assert_eq!(fs::read(&vacant).unwrap(), b"appeared after preflight");
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 4);
}

#[test]
fn diagnostics_reject_known_cloud_directories_even_on_a_local_volume() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let home = root.join("profile");
    fs::create_dir(&home).unwrap();
    for provider in ["CloudStorage", "mobile documents"] {
        let current = root.join("Library").join(provider).join("test-workspace");
        fs::create_dir_all(&current).unwrap();
        let workspace = SelectedWorkspace::select(&home, &current).unwrap();
        assert_eq!(
            workspace.diagnostics_directory(),
            Err(DiagnosticError::InvalidDestination)
        );
        assert_eq!(fs::read_dir(&current).unwrap().count(), 0);
    }
}
