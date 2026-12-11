use super::*;
use cap_std::ambient_authority;
use std::fs;

fn same(a: &Metadata, b: &Metadata) -> bool {
    use cap_std::fs::MetadataExt;
    // Only self-generated temporary files in these fixture directories.
    #[cfg(unix)]
    {
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(windows)]
    {
        a.creation_time() == b.creation_time() && a.file_size() == b.file_size()
    }
}
#[test]
fn partial_write_and_cancel_cleanup_without_changing_an_existing_sibling() {
    let d = tempfile::tempdir().unwrap();
    let dir = Dir::open_ambient_dir(d.path(), ambient_authority()).unwrap();
    fs::write(d.path().join("ordinary.zip"), b"previous archive").unwrap();
    let output = OsStr::new("new.zip");
    let fail = |f: &mut File, b: &[u8]| {
        f.write_all(&b[..3])?;
        Err(io::Error::other("synthetic write interruption"))
    };
    assert_eq!(
        save(&dir, output, b"synthetic", same, fail, || true),
        Err(E::SaveFailed)
    );
    assert_eq!(
        save(&dir, output, b"synthetic", same, Write::write_all, || false),
        Err(E::InvalidDestination)
    );
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    assert_eq!(
        fs::read(d.path().join("ordinary.zip")).unwrap(),
        b"previous archive"
    );
}
#[test]
fn final_cancellation_releases_owned_stage_and_target_that_appears_is_unchanged() {
    let d = tempfile::tempdir().unwrap();
    let dir = Dir::open_ambient_dir(d.path(), ambient_authority()).unwrap();
    let output = OsStr::new("new.zip");
    let other = || {
        fs::write(d.path().join(output), b"file from another ordinary writer").unwrap();
        true
    };
    assert_eq!(
        save(&dir, output, b"synthetic", same, Write::write_all, other),
        Err(E::DestinationExists)
    );
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
    assert_eq!(
        fs::read(d.path().join(output)).unwrap(),
        b"file from another ordinary writer"
    );
}

#[test]
fn stage_removed_during_confirmation_is_rejected_before_publication() {
    let directory = tempfile::tempdir().unwrap();
    let parent = Dir::open_ambient_dir(directory.path(), ambient_authority()).unwrap();
    let output = OsStr::new("new.zip");
    let staged_gone = || {
        let stage = fs::read_dir(directory.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        fs::remove_file(stage.path()).unwrap();
        true
    };

    assert_eq!(
        save(
            &parent,
            output,
            b"synthetic",
            same,
            Write::write_all,
            staged_gone
        ),
        Err(E::SaveFailed)
    );
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
}
#[test]
fn never_reports_success_for_staged_content_other_than_held_bytes() {
    let d = tempfile::tempdir().unwrap();
    let dir = Dir::open_ambient_dir(d.path(), ambient_authority()).unwrap();
    let wrong = |f: &mut File, _: &[u8]| f.write_all(b"123456789");
    assert_eq!(
        save(
            &dir,
            OsStr::new("new.zip"),
            b"synthetic",
            same,
            wrong,
            || true
        ),
        Err(E::SaveFailed)
    );
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
}
#[test]
fn fixed_status_distinguishes_known_no_output_and_indeterminate_publication() {
    assert!(E::PublicationUncertain.may_have_written());
    assert!(E::SavedWithCleanupIssue.may_have_written());
    for known in [
        E::InvalidDestination,
        E::SaveFailed,
        E::DestinationExists,
        E::CleanupFailed,
    ] {
        assert!(!known.may_have_written());
    }
}

#[test]
fn prepared_output_is_private_until_publication_and_revocation_cleans_it_up() {
    let directory = tempfile::tempdir().unwrap();
    let parent = Dir::open_ambient_dir(directory.path(), ambient_authority()).unwrap();
    let name = OsStr::new("report.zip");
    let staged = prepare(&parent, name, b"diagnostics", same, Write::write_all).unwrap();
    assert!(!directory.path().join(name).exists());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    assert_eq!(
        staged.publish(|| false).finish(),
        Err(E::InvalidDestination)
    );
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);

    let abandoned = prepare(&parent, name, b"diagnostics", same, Write::write_all).unwrap();
    drop(abandoned);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);

    let staged = prepare(&parent, name, b"diagnostics", same, Write::write_all).unwrap();
    let publication = staged.publish(|| true);
    assert_eq!(
        fs::read(directory.path().join(name)).unwrap(),
        b"diagnostics"
    );
    publication.finish().unwrap();
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}
