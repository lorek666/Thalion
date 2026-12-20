use std::fs;

use tempfile::tempdir;

use super::reader_gate;
use crate::store::open_lock_file;

#[test]
fn dashboard_reader_gate_preserves_exclusion_after_a_failed_reader() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("gate");
    let writer = open_lock_file(&path).unwrap();
    writer.lock().unwrap();
    for _ in 0..2 {
        assert!(matches!(
            reader_gate(&path),
            Err(crate::store::StoreError::UsageSnapshotUnavailable)
        ));
    }
    writer.unlock().unwrap();
    let reader = reader_gate(&path).unwrap().unwrap();
    assert!(matches!(
        writer.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(reader);
    writer.try_lock().unwrap();
    writer.unlock().unwrap();
}

#[cfg(unix)]
#[test]
fn snapshot_success_and_error_release_cloned_reader_gates() {
    use crate::store::lock::test_support::{assert_unlocked, capture};
    use crate::store::{DATABASE_OPEN_LOCK, Store, UsageAxis, read_usage_page};
    let directory = tempdir().unwrap();
    let home = dunce::canonicalize(directory.path()).unwrap();
    drop(Store::open_at(&home).unwrap());
    let path = home.join(DATABASE_OPEN_LOCK);
    let (_observer, inherited) = capture(&path).unwrap();
    assert!(
        read_usage_page(&home, UsageAxis::Model, None)
            .unwrap()
            .groups
            .is_empty()
    );
    assert!(!inherited.borrow().is_empty());
    assert_unlocked(&path).unwrap();
    let database = rusqlite::Connection::open(home.join("thalion.db")).unwrap();
    database
        .execute(
            "INSERT INTO schema_migrations(version,applied_at) VALUES(999,'fixture')",
            [],
        )
        .unwrap();
    drop(database);
    assert!(read_usage_page(&home, UsageAxis::Model, None).is_err());
    assert!(inherited.borrow().len() >= 2);
    assert_unlocked(&path).unwrap();
}

#[cfg(unix)]
#[test]
fn dashboard_reader_gate_unlocks_while_a_cloned_handle_survives() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("thalion.db.open.lock");
    fs::write(&path, b"").unwrap();
    let gate = reader_gate(&path).unwrap().unwrap();
    let inherited = gate.try_clone().unwrap();
    drop(gate);

    let contender = open_lock_file(&path).unwrap();
    assert!(
        contender.try_lock().is_ok(),
        "the reader gate survived after the dashboard snapshot returned"
    );
    drop(contender);
    drop(inherited);
}
