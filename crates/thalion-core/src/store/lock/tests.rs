use super::FileLockGuard;
use crate::store::open_lock_file;

#[test]
fn failed_contenders_never_unlock_the_existing_owner() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("lock");
    let mut owner = FileLockGuard::new(open_lock_file(&path).unwrap());
    owner.try_lock().unwrap();
    for _ in 0..2 {
        let mut contender = FileLockGuard::new(open_lock_file(&path).unwrap());
        assert!(matches!(
            contender.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
    }
    drop(owner);
    let mut next = FileLockGuard::new(open_lock_file(&path).unwrap());
    next.try_lock().unwrap();
}

#[test]
fn shared_guards_exclude_writers_until_every_reader_drops() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("lock");
    let mut first = FileLockGuard::new(open_lock_file(&path).unwrap());
    first.lock_shared().unwrap();
    let mut second = FileLockGuard::new(open_lock_file(&path).unwrap());
    second.try_lock_shared().unwrap();
    drop(first);
    let mut writer = FileLockGuard::new(open_lock_file(&path).unwrap());
    assert!(matches!(
        writer.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    drop(second);
    writer.try_lock().unwrap();
}

#[cfg(unix)]
#[test]
fn unwinding_releases_the_lock_with_a_cloned_handle_alive() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("lock");
    let mut guard = FileLockGuard::new(open_lock_file(&path).unwrap());
    guard.lock().unwrap();
    let inherited = guard.try_clone().unwrap();
    assert!(
        std::panic::catch_unwind(move || {
            let _held = guard;
            std::panic::resume_unwind(Box::new("fixture unwind"));
        })
        .is_err()
    );
    super::test_support::assert_unlocked(&path).unwrap();
    drop(inherited);
}
