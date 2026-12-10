use std::fs;
use std::path::Path;

use thalion_tools::SelectedWorkspace;

#[test]
fn selecting_a_folder_does_not_start_work_or_create_checkpoints() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("app");
    let folder = fixture.path().join("photos");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("sample.txt"), b"original").unwrap();

    let selected = SelectedWorkspace::select(&home, &folder).unwrap();
    assert_eq!(selected.path().file_name(), folder.file_name());
    assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    assert_eq!(fs::read(folder.join("sample.txt")).unwrap(), b"original");
}

#[test]
fn selection_requires_an_existing_directory_separate_from_app_data() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("app");
    let private = home.join("sessions");
    let sensitive = fixture.path().join(".ssh");
    let file = fixture.path().join("photo.jpg");
    fs::create_dir_all(&private).unwrap();
    fs::create_dir(&sensitive).unwrap();
    fs::write(&file, b"photo").unwrap();
    for rejected in [
        home.as_path(),
        &private,
        fixture.path(),
        &sensitive,
        &file,
        &fixture.path().join("not-created"),
        Path::new("relative"),
        fixture.path().ancestors().last().unwrap(),
    ] {
        assert!(SelectedWorkspace::select(&home, rejected).is_err());
    }
    assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
}

#[test]
fn a_task_and_its_undo_store_share_the_chosen_directory() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("app");
    let folder = fixture.path().join("work");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("note.txt"), b"chosen").unwrap();
    let selected = SelectedWorkspace::select(&home, &folder).unwrap();
    let store = selected.open_checkpoints().unwrap();
    let context = store.task_context("session".into(), "task".into()).unwrap();
    assert_eq!(context.workspace.as_path(), selected.path());
    assert_eq!(context.workspace_dir.read("note.txt").unwrap(), b"chosen");
}

#[cfg(unix)]
#[test]
fn moving_the_chosen_directory_requires_selecting_it_again() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("app");
    let folder = fixture.path().join("work");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&folder).unwrap();
    let selected = SelectedWorkspace::select(&home, &folder).unwrap();
    fs::rename(&folder, fixture.path().join("moved")).unwrap();
    fs::create_dir(&folder).unwrap();
    assert!(selected.open_checkpoints().is_err());
    assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn moving_the_app_profile_does_not_create_a_new_store_in_its_place() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("app");
    let folder = fixture.path().join("work");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&folder).unwrap();
    let selected = SelectedWorkspace::select(&home, &folder).unwrap();
    fs::rename(&home, fixture.path().join("previous-app")).unwrap();
    fs::create_dir(&home).unwrap();
    assert!(selected.open_checkpoints().is_err());
    assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
}

#[test]
fn display_text_is_not_used_to_reopen_a_native_folder() {
    use std::ffi::OsStr;
    #[cfg(target_os = "linux")]
    use std::os::unix::ffi::OsStrExt;

    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("app");
    #[cfg(target_os = "linux")]
    let name = OsStr::from_bytes(b"paper-\xff");
    #[cfg(not(target_os = "linux"))]
    let name = OsStr::new("资料 100% [Q4]");
    let folder = fixture.path().join(name);
    fs::create_dir(&home).unwrap();
    fs::create_dir(&folder).unwrap();
    let selected = SelectedWorkspace::select(&home, &folder).unwrap();
    assert_eq!(selected.path().file_name(), Some(name));
    let store = selected.open_checkpoints().unwrap();
    let context = store.task_context("session".into(), "task".into()).unwrap();
    assert_eq!(context.workspace.file_name(), Some(name));
}
