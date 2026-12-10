use super::*;

#[test]
fn late_discovery_and_old_checks_cannot_be_shown_or_saved() {
    let mut editor = Editor::<u8, u8, u8>::default();
    let session = editor.open().unwrap();
    editor.ready(session, 1).unwrap();
    let stamp = |revision| Ticket { session, revision };
    let (_, old) = editor.discover(stamp(1)).unwrap();
    let (_, newest) = editor.discover(stamp(2)).unwrap();
    assert!(old.is_cancelled());
    assert!(!newest.is_cancelled());
    assert!(editor.found(stamp(1), 9).is_err());
    editor.found(stamp(2), 10).unwrap();
    assert_eq!(editor.catalog(session, 2), Ok(&10));
    let (_, probing) = editor.probe(stamp(3), 2).unwrap();
    editor.invalidate(stamp(4), true).unwrap();
    assert!(probing.is_cancelled());
    assert!(editor.checked(stamp(3), 99).is_err());
    assert_eq!(editor.catalog(session, 2), Ok(&10));
    editor.probe(stamp(5), 2).unwrap();
    editor.checked(stamp(5), 12).unwrap();
    assert!(editor.confirm(stamp(6), 3).is_err());
    assert_eq!(editor.confirm(stamp(6), 5), Ok(&12));
    assert!(editor.confirm(stamp(6), 5).is_err());
    editor.invalidate(stamp(7), false).unwrap();
    assert!(editor.catalog(session, 2).is_err());
    assert!(editor.confirm(stamp(8), 5).is_err());
}

#[test]
fn changing_pages_cancels_work_and_an_old_close_cannot_close_the_new_page() {
    let mut editor = Editor::<u8, u8, u8>::default();
    let old = editor.open().unwrap();
    editor.ready(old, 1).unwrap();
    let (_, pending) = editor
        .discover(Ticket {
            session: old,
            revision: 1,
        })
        .unwrap();
    let new = editor.open().unwrap();
    assert!(pending.is_cancelled());
    assert!(editor.ready(old, 7).is_err());
    assert!(!editor.close(old));
    editor.ready(new, 2).unwrap();
    assert!(editor.ready(new, 3).is_err());
    assert_eq!(
        editor
            .discover(Ticket {
                session: new,
                revision: 1
            })
            .unwrap()
            .0,
        2
    );
    assert!(editor.close(new));
    assert!(
        editor
            .found(
                Ticket {
                    session: new,
                    revision: 1
                },
                8
            )
            .is_err()
    );
}
