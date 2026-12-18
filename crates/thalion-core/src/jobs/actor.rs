use super::*;
use crate::store::{JobOutcome, JobQueueLock};
use futures::FutureExt;
use std::{collections::HashMap, panic::AssertUnwindSafe, path::PathBuf};

type Reply<T> = oneshot::Sender<Result<T, JobError>>;
type Query = Box<dyn FnOnce(&mut JobQueue) + Send>;
pub(super) enum Command {
    #[cfg(test)]
    Barrier(Reply<()>),
    Query(Query),
    Cancel(Ulid, Reply<bool>),
    Stop(bool, Option<Reply<()>>),
    Progress(Arc<JobAttempt>, f64),
    Done(Arc<JobAttempt>, Option<JobRunOutcome>),
}
struct Worker {
    execution: JobExecution,
    cancel_requested: bool,
    cancel_result: Option<Result<bool, JobError>>,
    waiters: Vec<(Reply<bool>, bool)>,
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
    pub owner: JobQueueLock,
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
            #[cfg(test)]
            Command::Barrier(reply) => {
                let _ = reply.send(Ok(()));
                continue;
            }
            Command::Stop(true, reply) => {
                for worker in active.values_mut() {
                    worker.execution.cancel.cancel();
                    if worker.cancel_requested && worker.cancel_result.is_none() {
                        worker.cancel_result =
                            Some(queue.cancel_attempt(&worker.execution.attempt));
                    }
                }
                closing.get_or_insert_with(|| queue.pause_all().map(|_| ()));
                stops.extend(reply);
            }
            Command::Done(attempt, outcome) => {
                let worker_cancel_requested = active
                    .get(&attempt.id)
                    .is_some_and(|worker| worker.cancel_requested);
                let stored_cancel_result = active
                    .get_mut(&attempt.id)
                    .and_then(|worker| worker.cancel_result.take());
                let result = if let Some(result) = stored_cancel_result {
                    result
                } else if closing.is_some() {
                    Err(JobError::Unavailable)
                } else if worker_cancel_requested {
                    queue.cancel_attempt(&attempt)
                } else {
                    match outcome {
                        Some(JobRunOutcome::Succeeded) => {
                            queue.finish(&attempt, JobOutcome::Succeeded)
                        }
                        Some(JobRunOutcome::Failed) => queue.finish(&attempt, JobOutcome::Failed),
                        Some(JobRunOutcome::Cancelled) => queue.cancel_attempt(&attempt),
                        None => Err(JobError::Unavailable),
                    }
                };
                if closing.is_none() && result.is_err() {
                    closing = Some(Err(JobError::Unavailable));
                }
                if let Some(worker) = active.remove(&attempt.id) {
                    if let Ok(mut active_cancels) = start.active_cancels.lock() {
                        active_cancels.remove(&attempt.id);
                    }
                    for (reply, first_cancel) in worker.waiters {
                        let result = if first_cancel {
                            result
                        } else {
                            result.map(|_| false)
                        };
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
                    let first_cancel = !worker.cancel_requested;
                    worker.cancel_requested = true;
                    worker.waiters.push((reply, first_cancel));
                    // The handler's Done command persists cancellation after cleanup.
                    // Avoid claiming or publishing unrelated queue state while it exits.
                    continue;
                } else {
                    let _ = reply.send(queue.cancel(id));
                }
            }
            Command::Stop(false, reply) => {
                for worker in active.values_mut() {
                    worker.execution.cancel.cancel();
                    if worker.cancel_requested && worker.cancel_result.is_none() {
                        worker.cancel_result =
                            Some(queue.cancel_attempt(&worker.execution.attempt));
                    }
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
                    cancel_requested: false,
                    cancel_result: None,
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
