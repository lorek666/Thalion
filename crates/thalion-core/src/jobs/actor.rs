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
    Done(Arc<JobAttempt>, JobRunOutcome),
}
struct Worker {
    execution: JobExecution,
    waiters: Vec<(Reply<bool>, Result<bool, JobError>)>,
}
pub(super) struct Start {
    pub home: PathBuf,
    pub owner: std::fs::File,
    pub runtime: tokio::runtime::Handle,
    pub handler: Arc<dyn JobHandler>,
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: broadcast::Sender<JobEvent>,
}
pub(super) fn run(start: Start, mut rx: mpsc::UnboundedReceiver<Command>) {
    let Ok(mut queue) = JobQueue::open_reserved(&start.home, start.owner) else {
        return;
    };
    let mut active = HashMap::<Ulid, Worker>::new();
    let mut known = HashMap::new();
    let mut stops = Vec::new();
    let mut closing = false;
    while let Some(command) = rx.blocking_recv() {
        match command {
            Command::Query(op) => {
                if !closing {
                    op(&mut queue);
                }
            }
            Command::Progress(attempt, progress) => {
                let _ = queue.report(&attempt, progress);
            }
            Command::Cancel(id, reply) => {
                if let Some(worker) = active.get_mut(&id) {
                    let result = queue.cancel_attempt(&worker.execution.attempt);
                    worker.execution.cancel.cancel();
                    worker.waiters.push((reply, result));
                } else {
                    let result = queue.cancel(id);
                    let _ = reply.send(result);
                }
            }
            Command::Stop(pause, reply) => {
                let result = if pause {
                    queue.pause_all().map(|_| ())
                } else {
                    queue.cancel_all().map(|_| ())
                };
                closing |= pause;
                if !pause && result.is_err() {
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                } else {
                    for worker in active.values() {
                        worker.execution.cancel.cancel();
                    }
                    if let Some(reply) = reply {
                        stops.push((reply, result));
                    }
                }
            }
            Command::Done(attempt, outcome) => {
                let result = match outcome {
                    JobRunOutcome::Succeeded => queue.finish(&attempt, JobOutcome::Succeeded),
                    JobRunOutcome::Failed => queue.finish(&attempt, JobOutcome::Failed),
                    JobRunOutcome::Cancelled => queue.cancel_attempt(&attempt),
                };
                if result.is_err() {
                    closing = true;
                    let _ = queue.pause_all();
                    for worker in active.values() {
                        worker.execution.cancel.cancel();
                    }
                }
                if let Some(worker) = active.remove(&attempt.id) {
                    for (reply, result) in worker.waiters {
                        let _ = reply.send(result);
                    }
                }
            }
        }
        publish(&queue, &start.events, &mut known);
        if active.is_empty() && (closing || !stops.is_empty()) {
            if closing {
                drop(queue);
                for (reply, result) in stops {
                    let _ = reply.send(result);
                }
                return;
            }
            for (reply, result) in stops.drain(..) {
                let _ = reply.send(result);
            }
            continue;
        }
        if closing || !stops.is_empty() {
            continue;
        }
        while active.len() < 2 {
            let Ok(Some(attempt)) = queue.claim() else {
                break;
            };
            let attempt = Arc::new(attempt);
            let execution = JobExecution {
                attempt: attempt.clone(),
                cancel: CancelToken::new(),
                commands: start.commands.clone(),
            };
            active.insert(
                attempt.id,
                Worker {
                    execution: execution.clone(),
                    waiters: Vec::new(),
                },
            );
            let handler = start.handler.clone();
            let sender = start.commands.clone();
            start.runtime.spawn(async move {
                let outcome = AssertUnwindSafe(async { handler.run(execution).await })
                    .catch_unwind()
                    .await
                    .unwrap_or(JobRunOutcome::Failed);
                let _ = sender.send(Command::Done(attempt, outcome));
            });
        }
        publish(&queue, &start.events, &mut known);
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
