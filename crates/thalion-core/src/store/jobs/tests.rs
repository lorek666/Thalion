use super::*;
use tempfile::tempdir;

fn enqueue(queue: &mut JobQueue, kind: JobKind) -> Ulid {
    queue
        .enqueue(kind, Ulid::generate(), OffsetDateTime::UNIX_EPOCH)
        .unwrap()
}

#[test]
fn jobs_prioritize_compaction_limit_parallelism_and_keep_terminal_results() {
    let home = tempdir().unwrap();
    let mut queue = JobQueue::open_at(home.path()).unwrap();
    let first = enqueue(&mut queue, JobKind::McpRefresh);
    let second = enqueue(&mut queue, JobKind::MemoryExtract);
    let priority = enqueue(&mut queue, JobKind::Compact);
    let compact = queue.claim().unwrap().unwrap();
    assert_eq!(compact.id, priority);
    let refresh = queue.claim().unwrap().unwrap();
    assert_eq!(refresh.id, first);
    assert!(queue.claim().unwrap().is_none());
    assert!(queue.report(&refresh, 0.42).unwrap());
    for invalid in [0.0, 0.2, 1.01, -1.0, f64::NAN, f64::INFINITY] {
        assert!(!queue.report(&refresh, invalid).unwrap());
    }
    let manifest = queue.running().unwrap();
    assert_eq!(manifest.len(), 2);
    assert!(
        manifest
            .iter()
            .any(|j| j.id == first.to_string() && j.kind == "mcp_refresh" && j.progress == "42%")
    );
    assert!(queue.finish(&compact, JobOutcome::Succeeded).unwrap());
    assert!(!queue.finish(&compact, JobOutcome::Failed).unwrap());
    assert!(!queue.cancel(priority).unwrap());
    let extract = queue.claim().unwrap().unwrap();
    assert_eq!(extract.id, second);
    assert!(queue.finish(&extract, JobOutcome::Failed).unwrap());
    assert!(queue.cancel(first).unwrap());
    assert!(!queue.report(&refresh, 0.9).unwrap());
    assert!(!queue.finish(&refresh, JobOutcome::Succeeded).unwrap());
    assert!(queue.running().unwrap().is_empty());
    drop(queue);
    let queue = JobQueue::open_at(home.path()).unwrap();
    let rows = queue.list().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].status, JobStatus::Cancelled);
    assert_eq!(rows[1].status, JobStatus::Failed);
    assert_eq!(rows[2].status, JobStatus::Succeeded);
    assert_eq!(rows[2].progress, 1.0);
}

#[test]
fn jobs_reopen_paused_require_explicit_resume_and_ignore_old_worker_receipts() {
    let home = tempdir().unwrap();
    let other = tempdir().unwrap();
    let mut queue = JobQueue::open_at(home.path()).unwrap();
    let id = enqueue(&mut queue, JobKind::Scheduled);
    let old = queue.claim().unwrap().unwrap();
    assert!(queue.report(&old, 0.25).unwrap());
    let waiting = enqueue(&mut queue, JobKind::CheckpointGc);
    assert!(matches!(
        JobQueue::open_at(home.path()),
        Err(JobError::AlreadyRunning)
    ));
    assert!(
        JobQueue::open_at(other.path())
            .unwrap()
            .list()
            .unwrap()
            .is_empty()
    );
    let history = crate::store::Store::open_at(home.path()).unwrap();
    assert_eq!(queue.list().unwrap()[0].status, JobStatus::Running);
    drop(queue);
    let mut reopened = JobQueue::open_at(home.path()).unwrap();
    assert!(
        reopened
            .list()
            .unwrap()
            .iter()
            .all(|j| j.status == JobStatus::Paused)
    );
    assert!(reopened.claim().unwrap().is_none());
    assert!(reopened.cancel(waiting).unwrap());
    assert!(!reopened.resume(waiting).unwrap());
    assert!(reopened.resume(id).unwrap());
    assert!(!reopened.resume(id).unwrap());
    let new = reopened.claim().unwrap().unwrap();
    assert_eq!((new.id, new.target), (old.id, old.target));
    assert_eq!(reopened.list().unwrap()[0].progress, 0.25);
    assert!(!reopened.report(&old, 0.9).unwrap());
    assert!(!reopened.finish(&old, JobOutcome::Succeeded).unwrap());
    assert_eq!(reopened.pause_all().unwrap(), 1);
    assert_eq!(reopened.pause_all().unwrap(), 0);
    assert!(!reopened.finish(&new, JobOutcome::Failed).unwrap());
    let raw: String = history
        .conn
        .query_row(
            "SELECT payload_json FROM jobs WHERE id=?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        payload,
        serde_json::json!({"target":old.target,"attempt":null})
    );
}

#[test]
fn jobs_exit_pauses_queued_and_running_before_reopen() {
    let home = tempdir().unwrap();
    let mut queue = JobQueue::open_at(home.path()).unwrap();
    let running = enqueue(&mut queue, JobKind::McpRefresh);
    let pending = enqueue(&mut queue, JobKind::MemoryExtract);
    let attempt = queue.claim().unwrap().unwrap();
    assert_eq!(attempt.id, running);
    assert_eq!(queue.pause_all().unwrap(), 2);
    assert!(
        queue
            .list()
            .unwrap()
            .iter()
            .all(|row| row.status == JobStatus::Paused)
    );
    assert!(!queue.report(&attempt, 0.5).unwrap());
    assert!(queue.resume(pending).unwrap());
    assert_eq!(queue.claim().unwrap().unwrap().id, pending);
    assert!(queue.claim().unwrap().is_none());
}

#[test]
fn jobs_skip_malformed_records_without_blocking_valid_work() {
    let home = tempdir().unwrap();
    let mut queue = JobQueue::open_at(home.path()).unwrap();
    let broken = enqueue(&mut queue, JobKind::Compact);
    queue
        .conn
        .execute(
            "UPDATE jobs SET payload_json=x'ff' WHERE id=?1",
            [broken.to_string()],
        )
        .unwrap();
    let future = enqueue(&mut queue, JobKind::Compact);
    queue
        .conn
        .execute(
            "UPDATE jobs SET kind='future' WHERE id=?1",
            [future.to_string()],
        )
        .unwrap();
    let valid = enqueue(&mut queue, JobKind::CheckpointGc);
    assert_eq!(queue.claim().unwrap().unwrap().id, valid);
    assert!(queue.claim().unwrap().is_none());
    assert_eq!(queue.list().unwrap().len(), 1);
}

#[test]
fn jobs_recover_interrupted_rows_without_claiming_unknown_or_malformed_work() {
    let home = tempdir().unwrap();
    let history = crate::store::Store::open_at(home.path()).unwrap();
    let id = Ulid::generate();
    history
        .conn
        .execute(
            "INSERT INTO jobs(id,kind,status,progress,payload_json,created_at)
        VALUES (?1,'mcp_refresh','running',0.3,'{}','2026-01-01T00:00:00Z')",
            [id.to_string()],
        )
        .unwrap();
    let mut queue = JobQueue::open_at(home.path()).unwrap();
    assert!(queue.claim().unwrap().is_none());
    assert!(!queue.resume(id).unwrap());
    let second = enqueue(&mut queue, JobKind::Compact);
    assert_eq!(queue.claim().unwrap().unwrap().id, second);
    assert_eq!(queue.list().unwrap().len(), 1);
    assert_eq!(
        history
            .conn
            .query_row(
                "SELECT status FROM jobs WHERE id=?1",
                [id.to_string()],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "paused"
    );
}

#[test]
fn jobs_cancel_attempt_cannot_replace_a_paused_or_superseded_attempt() {
    let home = tempdir().unwrap();
    let mut queue = JobQueue::open_at(home.path()).unwrap();
    let id = enqueue(&mut queue, JobKind::Scheduled);
    let attempt = queue.claim().unwrap().unwrap();
    assert!(queue.cancel_attempt(&attempt).unwrap());
    assert_eq!(queue.list().unwrap()[0].status, JobStatus::Cancelled);
    assert!(!queue.cancel_attempt(&attempt).unwrap());
    assert!(!queue.resume(id).unwrap());

    let paused_id = enqueue(&mut queue, JobKind::MemoryExtract);
    let paused = queue.claim().unwrap().unwrap();
    assert_eq!(paused.id, paused_id);
    assert_eq!(queue.pause_all().unwrap(), 1);
    assert!(!queue.cancel_attempt(&paused).unwrap());
    assert_eq!(queue.list().unwrap()[1].status, JobStatus::Paused);
    assert!(queue.resume(paused_id).unwrap());
    let retry = queue.claim().unwrap().unwrap();
    assert_ne!(retry.attempt_id(), paused.attempt_id());
    assert!(!queue.cancel_attempt(&paused).unwrap());
    assert!(!queue.report(&paused, 1.0).unwrap());
    assert!(!queue.finish(&paused, JobOutcome::Failed).unwrap());
    assert_eq!(queue.list().unwrap()[1].status, JobStatus::Running);
}

#[test]
fn jobs_cancel_all_changes_only_queued_and_running_rows() {
    let home = tempdir().unwrap();
    let mut queue = JobQueue::open_at(home.path()).unwrap();
    let running_id = enqueue(&mut queue, JobKind::Scheduled);
    let queued_id = enqueue(&mut queue, JobKind::MemoryExtract);
    let queued_other_id = enqueue(&mut queue, JobKind::CheckpointGc);
    let running = queue.claim().unwrap().unwrap();
    assert!(queue.finish(&running, JobOutcome::Failed).unwrap());
    let succeeded = queue.claim().unwrap().unwrap();
    assert_eq!(succeeded.id, queued_id);
    assert!(queue.finish(&succeeded, JobOutcome::Succeeded).unwrap());
    assert!(!queue.cancel_attempt(&succeeded).unwrap());
    assert!(!queue.cancel(queued_id).unwrap());
    let paused_id = enqueue(&mut queue, JobKind::Scheduled);
    queue.pause_all().unwrap();
    assert!(queue.resume(queued_other_id).unwrap());
    let running = queue.claim().unwrap().unwrap();
    assert_eq!(running.id, queued_other_id);
    let pending_id = enqueue(&mut queue, JobKind::Compact);
    let changed = queue.cancel_all().unwrap();
    assert_eq!(changed, 2);
    assert_eq!(
        queue
            .list()
            .unwrap()
            .iter()
            .find(|row| row.id == paused_id)
            .unwrap()
            .status,
        JobStatus::Paused
    );
    assert_eq!(
        queue
            .list()
            .unwrap()
            .iter()
            .find(|row| row.id == running_id)
            .unwrap()
            .status,
        JobStatus::Failed
    );
    assert_eq!(
        queue
            .list()
            .unwrap()
            .iter()
            .find(|row| row.id == queued_id)
            .unwrap()
            .status,
        JobStatus::Succeeded
    );
    assert_eq!(
        queue
            .list()
            .unwrap()
            .iter()
            .find(|row| row.id == queued_other_id)
            .unwrap()
            .status,
        JobStatus::Cancelled
    );
    assert_eq!(
        queue
            .list()
            .unwrap()
            .iter()
            .find(|row| row.id == pending_id)
            .unwrap()
            .status,
        JobStatus::Cancelled
    );
}

#[test]
fn jobs_reservation_conflicts_do_not_release_the_existing_owner() {
    let home = tempdir().unwrap();
    let first = JobQueue::reserve(home.path()).unwrap();
    assert!(matches!(
        JobQueue::reserve(home.path()),
        Err(JobError::AlreadyRunning)
    ));
    assert!(matches!(
        JobQueue::reserve(home.path()),
        Err(JobError::AlreadyRunning)
    ));
    drop(first);
    assert!(JobQueue::reserve(home.path()).is_ok());
}

#[cfg(unix)]
#[test]
fn jobs_reservation_drop_unlocks_while_a_cloned_file_handle_is_alive() {
    let home = tempdir().unwrap();
    let owner = JobQueue::reserve(home.path()).unwrap();
    let inherited = owner.try_clone().unwrap();
    assert!(matches!(
        JobQueue::reserve(home.path()),
        Err(JobError::AlreadyRunning)
    ));

    drop(owner);

    let reopened = JobQueue::reserve(home.path());
    assert!(reopened.is_ok(), "reservation remained locked by cloned fd");
    drop(reopened);
    drop(inherited);
}

#[cfg(unix)]
#[test]
fn jobs_queue_drop_unlocks_while_a_cloned_file_handle_is_alive() {
    let home = tempdir().unwrap();
    let queue = JobQueue::open_at(home.path()).unwrap();
    let inherited = queue._owner.try_clone().unwrap();
    assert!(matches!(
        JobQueue::reserve(home.path()),
        Err(JobError::AlreadyRunning)
    ));

    drop(queue);

    let reopened = JobQueue::reserve(home.path());
    assert!(reopened.is_ok(), "queue drop left its cloned fd locked");
    drop(reopened);
    drop(inherited);
}

#[cfg(unix)]
#[test]
fn jobs_open_reserved_failure_unlocks_while_a_cloned_file_handle_is_alive() {
    let home = tempdir().unwrap();
    let owner = JobQueue::reserve(home.path()).unwrap();
    let inherited = owner.try_clone().unwrap();
    std::fs::create_dir(home.path().join(crate::store::DATABASE_FILE)).unwrap();

    assert!(matches!(
        JobQueue::open_reserved(home.path(), owner),
        Err(JobError::Unavailable)
    ));

    let reopened = JobQueue::reserve(home.path());
    assert!(
        reopened.is_ok(),
        "failed queue open left its cloned fd locked"
    );
    drop(reopened);
    drop(inherited);
}
