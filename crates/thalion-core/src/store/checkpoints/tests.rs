use super::*;

#[test]
fn checkpoints_round_trip_in_task_order_and_restore_exactly_once() {
    let home = tempfile::tempdir().unwrap();
    let mut store = Store::open_at(home.path()).unwrap();
    let created_at = CheckpointRecord::timestamp(SystemTime::UNIX_EPOCH).unwrap();
    let first = CheckpointRecord {
        id: "a".into(),
        task_id: "task".into(),
        path: "recipe.txt".into(),
        op: "modify".into(),
        backup_path: Some("checkpoints/task/a".into()),
        existed_before: true,
        created_at: created_at.clone(),
        restored_at: None,
    };
    let second = CheckpointRecord {
        id: "b".into(),
        path: "new.txt".into(),
        op: "create".into(),
        backup_path: None,
        existed_before: false,
        ..first.clone()
    };
    let other = CheckpointRecord {
        id: "c".into(),
        task_id: "other".into(),
        ..first.clone()
    };
    for checkpoint in [&second, &other, &first] {
        store.insert_checkpoint(checkpoint).unwrap();
    }
    assert!(store.insert_checkpoint(&first).is_err());
    assert_eq!(
        store.task_checkpoints("task").unwrap(),
        [first.clone(), second.clone()]
    );
    assert_eq!(
        store.task_checkpoints("other").unwrap(),
        std::slice::from_ref(&other)
    );

    let restored_at = "1970-01-01T00:01:00Z";
    assert!(
        !store
            .mark_checkpoints_restored("task", &["a", "missing"], restored_at)
            .unwrap()
    );
    assert_eq!(
        store.task_checkpoints("task").unwrap(),
        [first.clone(), second.clone()]
    );
    assert!(
        !store
            .mark_checkpoints_restored("other", &["a"], restored_at)
            .unwrap()
    );
    assert!(
        store
            .mark_checkpoints_restored("task", &["a"], restored_at)
            .unwrap()
    );
    assert!(
        !store
            .mark_checkpoints_restored("task", &["a"], "1970-01-01T00:02:00Z")
            .unwrap()
    );
    drop(store);

    let store = Store::open_at(home.path()).unwrap();
    let expected = CheckpointRecord {
        restored_at: Some(restored_at.to_owned()),
        ..first
    };
    assert_eq!(store.task_checkpoints("task").unwrap(), [expected, second]);
    store.delete_task_checkpoints("task").unwrap();
    assert!(store.task_checkpoints("task").unwrap().is_empty());
    assert_eq!(store.task_checkpoints("other").unwrap(), [other]);
}
