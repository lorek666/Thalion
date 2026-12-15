use super::*;
use crate::store::JobOutcome;
use futures::FutureExt;
use std::{collections::HashMap, panic::AssertUnwindSafe, path::PathBuf};

type Reply<T> = oneshot::Sender<Result<T, JobError>>;
type Query = Box<dyn FnOnce(&mut JobQueue) + Send>;
pub(super) enum Command {
    Query(Query),
    Cancel(Ulid, Reply<bool>),
    Stop(bool, Option<Reply<()>>),
    Progress(Arc<JobAttempt>, f64),
    Done(Arc<JobAttempt>, Option<JobRunOutcome>),
}
struct Worker {
    execution: JobExecution,
    waiters: Vec<(Reply<bool>, Result<bool, JobError>)>,
}

// Construct before spawn so even an unpolled future releases its slot.
// No outcome means the runtime dropped the future, not a user cancellation.
struct WorkerCompletion {
    attempt: Arc<JobAttempt>,
    sender: mpsc::UnboundedSender<Command>,
    outcome: Option<JobRunOutcome>,
}
impl Drop for WorkerCompletion {
    fn drop(&mut self) {
        let _ = self
            .sender
            .send(Command::Done(self.attempt.clone(), self.outcome));
    }
}

pub(super) struct Start {
    pub home: PathBuf,
    pub owner: std::fs::File,
    pub runtime: tokio::runtime::Handle,
    pub handler: Arc<dyn JobHandler>,
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: broadcast::Sender<JobEvent>,
    pub active_cancels: ActiveCancels,
}
pub(super) fn run(start: Start, mut rx: mpsc::UnboundedReceiver<Command>) {
    let Ok(mut queue) = JobQueue::open_reserved(&start.home, start.owner) else {
        return;
    };
    let Ok(initial_rows) = queue.list() else {
        return;
    };
    let mut active = HashMap::<Ulid, Worker>::new();
    let mut known: HashMap<_, _> = initial_rows
        .into_iter()
        .map(|row| (row.id, row.status))
        .collect();
    let mut stops = Vec::new();
    let mut closing = None;
    while let Some(command) = rx.blocking_recv() {
        match command {
            Command::Stop(true, reply) => {
                for worker in active.values() {
                    worker.execution.cancel.cancel();
                }
                closing.get_or_insert_with(|| queue.pause_all().map(|_| ()));
                stops.extend(reply);
            }
            Command::Done(attempt, outcome) => {
                if closing.is_none() {
                    let result = match outcome {
                        Some(JobRunOutcome::Succeeded) => {
                            queue.finish(&attempt, JobOutcome::Succeeded)
                        }
                        Some(JobRunOutcome::Failed) => queue.finish(&attempt, JobOutcome::Failed),
                        Some(JobRunOutcome::Cancelled) => queue.cancel_attempt(&attempt),
                        None => Err(JobError::Unavailable),
                    };
                    if result.is_err() {
                        closing = Some(Err(JobError::Unavailable));
                    }
                }
                if let Some(worker) = active.remove(&attempt.id) {
                    if let Ok(mut active_cancels) = start.active_cancels.lock() {
                        active_cancels.remove(&attempt.id);
                    }
                    for (reply, result) in worker.waiters {
                        let _ = reply.send(result);
                    }
                }
            }
            Command::Cancel(_, reply) if closing.is_some() => {
                let _ = reply.send(Err(JobError::Unavailable));
                continue;
            }
            Command::Stop(false, reply) if closing.is_some() => {
                if let Some(reply) = reply {
                    let _ = reply.send(Err(JobError::Unavailable));
                }
                continue;
            }
            _ if closing.is_some() => continue,
            Command::Query(op) => op(&mut queue),
            Command::Progress(attempt, progress) => {
                let should_report = start
                    .active_cancels
                    .lock()
                    .ok()
                    .and_then(|active| active.get(&attempt.id).cloned())
                    .is_some_and(|cancel| !cancel.is_cancelled());
                if should_report {
                    let _ = queue.report(&attempt, progress);
                }
                continue;
            }
            Command::Cancel(id, reply) => {
                if let Some(worker) = active.get_mut(&id) {
                    worker.execution.cancel.cancel();
                    let result = queue.cancel_attempt(&worker.execution.attempt);
                    worker.waiters.push((reply, result));
                } else {
                    let _ = reply.send(queue.cancel(id));
                }
            }
            Command::Stop(false, reply) => {
                for worker in active.values() {
                    worker.execution.cancel.cancel();
                }
                if let Err(error) = queue.cancel_all() {
                    closing = Some(Err(error));
                }
                stops.extend(reply);
            }
        }
        publish(&queue, &start.events, &mut known);
        if closing.is_none() && active.is_empty() {
            for reply in stops.drain(..) {
                let _ = reply.send(Ok(()));
            }
        }
        while closing.is_none() && stops.is_empty() && active.len() < 2 {
            let attempt = match queue.claim() {
                Ok(Some(attempt)) => Arc::new(attempt),
                Ok(None) => break,
                Err(error) => {
                    closing = Some(Err(error));
                    break;
                }
            };
            let execution = JobExecution {
                attempt: attempt.clone(),
                cancel: CancelToken::new(),
                commands: start.commands.clone(),
            };
            if let Ok(mut active_cancels) = start.active_cancels.lock() {
                active_cancels.insert(attempt.id, execution.cancel.clone());
            }
            active.insert(
                attempt.id,
                Worker {
                    execution: execution.clone(),
                    waiters: Vec::new(),
                },
            );
            let handler = start.handler.clone();
            let completion = WorkerCompletion {
                attempt,
                sender: start.commands.clone(),
                outcome: None,
            };
            start.runtime.spawn(async move {
                let mut completion = completion;
                let outcome = AssertUnwindSafe(async { handler.run(execution).await })
                    .catch_unwind()
                    .await
                    .unwrap_or(JobRunOutcome::Failed);
                completion.outcome = Some(outcome);
                drop(completion);
            });
            publish(&queue, &start.events, &mut known);
        }
        if matches!(closing, Some(Err(_))) {
            // Revoke outstanding attempts if storage still permits it.
            let _ = queue.pause_all();
            publish(&queue, &start.events, &mut known);
        }
        if closing.is_some() || !stops.is_empty() {
            for worker in active.values() {
                worker.execution.cancel.cancel();
            }
        }
        if closing.is_some() && active.is_empty() {
            // Drain accepted requests, including concurrent shutdown waiters.
            rx.close();
        }
    }
    drop(queue);
    for reply in stops {
        let _ = reply.send(closing.unwrap_or(Err(JobError::Unavailable)));
    }
}

fn publish(
    queue: &JobQueue,
    events: &broadcast::Sender<JobEvent>,
    known: &mut HashMap<Ulid, JobStatus>,
) {
    if let Ok(rows) = queue.list() {
        for row in rows {
            if known.insert(row.id, row.status) != Some(row.status) {
                let _ = events.send(JobEvent {
                    id: row.id,
                    kind: row.kind,
                    status: row.status,
                });
            }
        }
    }
}
