use super::*;

#[test]
fn leaving_a_saved_model_page_revokes_its_folder_picker() {
    let mut window = super::super::WindowState::default();
    let session = window.editor.open().unwrap();
    assert!(window.editor.close(session));
    window.folder.activate(Some(session));
    assert!(window.close_model_page(session));
    assert_eq!(window.folder.begin(session), Err(FolderError::Changed));
}

#[test]
fn a_picker_needs_a_confirmed_model_and_only_one_dialog_may_be_pending() {
    let mut gate = FolderGate::default();
    assert_eq!(gate.begin(1), Err(FolderError::Changed));
    gate.activate(Some(1));
    gate.begin(1).unwrap();
    assert_eq!(gate.begin(1), Err(FolderError::Busy));
    gate.activate(Some(2));
    assert_eq!(gate.begin(2), Err(FolderError::Busy));
    assert!(matches!(
        gate.finish(1, Ok(None)),
        Err(FolderError::Changed)
    ));
    gate.begin(2).unwrap();
    assert!(!gate.leave(1));
    assert!(matches!(
        gate.finish(2, Ok(None)),
        Ok(FolderReply::Cancelled)
    ));
    assert!(gate.leave(2));
    assert_eq!(gate.begin(2), Err(FolderError::Changed));
}

#[test]
fn returning_to_the_picker_only_revokes_the_matching_conversation() {
    let home = tempfile::tempdir().unwrap();
    let picked = tempfile::tempdir().unwrap();
    let mut gate = FolderGate::default();
    gate.confirm(4, false);
    gate.begin(4).unwrap();
    let selection = SelectedWorkspace::select(home.path(), picked.path()).unwrap();
    let FolderReply::Selected {
        id,
        tools_available,
        ..
    } = gate.finish(4, Ok(Some(selection))).unwrap()
    else {
        unreachable!()
    };
    assert!(!tools_available);
    let old = gate.conversation(4, id).unwrap();
    assert!(!gate.release_choice(4, id + 1));
    assert!(!gate.release_choice(5, id));
    assert!(gate.release_choice(4, id));
    assert!(!old.pause_for_picker());
    assert!(matches!(gate.conversation(4, id), Err(TaskError::Changed)));
    gate.begin(4).unwrap();
}

#[test]
fn cancel_or_error_preserves_a_choice_but_leaving_discards_its_authority() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("app");
    let chosen = fixture.path().join("papers");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&chosen).unwrap();
    let mut gate = FolderGate::default();
    gate.confirm(8, true);
    gate.begin(8).unwrap();
    let folder = SelectedWorkspace::select(&home, &chosen).unwrap();
    let (id, display_path) = match gate.finish(8, Ok(Some(folder))).unwrap() {
        FolderReply::Selected {
            id,
            display_path,
            tools_available,
            diagnostics_available,
        } => {
            assert!(tools_available);
            assert_eq!(diagnostics_available, cfg!(target_os = "macos"));
            Some((id, display_path))
        }
        FolderReply::Cancelled => None,
    }
    .unwrap();
    assert!(display_path.ends_with("papers"));
    gate.begin(8).unwrap();
    assert!(matches!(
        gate.finish(8, Ok(None)),
        Ok(FolderReply::Cancelled)
    ));
    gate.begin(8).unwrap();
    assert!(matches!(
        gate.finish(8, Err(FolderError::Unavailable)),
        Err(FolderError::Unavailable)
    ));
    assert_eq!(gate.selected.as_ref().map(|(number, _)| *number), Some(id));
    gate.begin(8).unwrap();
    assert!(gate.leave(8));
    let late = SelectedWorkspace::select(&home, &chosen).unwrap();
    assert!(matches!(
        gate.finish(8, Ok(Some(late))),
        Err(FolderError::Changed)
    ));
    assert!(gate.selected.is_none());
}
