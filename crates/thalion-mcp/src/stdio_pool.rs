use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
    thread::{self, JoinHandle},
    time::Instant,
};

use tokio::{
    runtime::Builder,
    sync::watch,
    time::{sleep, timeout},
};
use tracing::subscriber::{NoSubscriber, with_default};

use crate::{
    DirectoryBinding, ProcessRestart, RestartStatus, StdioLaunch, StdioPipes,
    connected::{DIRECTORY_TIMEOUT, DirectoryConnection},
    pool::DirectorySnapshot,
};

/// Read-only directories for locally authorized stdio services.
/// Each service owns one lazy worker and can retry only after cleanup.
pub struct StdioDirectoryPool {
    slots: BTreeMap<String, Slot>,
}

struct Slot {
    binding: DirectoryBinding,
    launch: StdioLaunch,
    worker: OnceLock<Option<Worker>>,
}

type AttemptView = Option<watch::Receiver<DirectorySnapshot>>;

struct Worker {
    closing: watch::Sender<bool>,
    attempts: watch::Receiver<AttemptView>,
    finished: watch::Receiver<Option<bool>>,
    thread: JoinHandle<()>,
}

impl StdioDirectoryPool {
    /// Validate the host's bindings without starting any program.
    pub fn new(
        bindings: impl IntoIterator<Item = (DirectoryBinding, StdioLaunch)>,
    ) -> Option<Self> {
        let mut slots = BTreeMap::new();
        let mut labels = BTreeSet::new();
        for (binding, launch) in bindings {
            binding.register_labels(&mut labels)?;
            let std::collections::btree_map::Entry::Vacant(entry) =
                slots.entry(binding.local_id.clone())
            else {
                return None;
            };
            entry.insert(Slot {
                binding,
                launch,
                worker: OnceLock::new(),
            });
        }
        Some(Self { slots })
    }

    /// Return a complete current directory, waiting through bounded restart attempts.
    pub async fn directory(&self, local_id: &str) -> Option<Arc<[String]>> {
        let slot = self.slots.get(local_id)?;
        let worker = slot.worker.get_or_init(|| Worker::start(slot)).as_ref()?;
        let mut closing = worker.closing.subscribe();
        let mut attempts = worker.attempts.clone();
        loop {
            let current = attempts.borrow_and_update().clone();
            if let Some(mut view) = current {
                tokio::select! {
                    biased;
                    _ = closing.wait_for(|closed| *closed) => return None,
                    next = attempts.changed() => { next.ok()?; continue; }
                    snapshot = view.wait_for(|value| !matches!(value, DirectorySnapshot::Pending)) => {
                        if let Ok(snapshot) = snapshot
                            && let DirectorySnapshot::Ready(labels) = &*snapshot
                        {
                            return Some(labels.clone());
                        }
                    }
                }
            }
            tokio::select! {
                biased;
                _ = closing.wait_for(|closed| *closed) => return None,
                next = attempts.changed() => { next.ok()?; }
            }
        }
    }

    /// Permanently close one service and report whether cleanup completed.
    pub async fn close(&self, local_id: &str) -> bool {
        let Some(slot) = self.slots.get(local_id) else {
            return false;
        };
        match slot.request_close() {
            Some(worker) => worker.wait_for_cleanup().await,
            None => true,
        }
    }

    /// Stop all workers, including those waiting to retry, and await cleanup.
    pub async fn close_all(&self) -> bool {
        let workers: Vec<_> = self
            .slots
            .values()
            .filter_map(Slot::request_close)
            .collect();
        let mut clean = true;
        for worker in workers {
            clean &= worker.wait_for_cleanup().await;
        }
        clean
    }
}

impl Drop for StdioDirectoryPool {
    fn drop(&mut self) {
        let workers: Vec<_> = std::mem::take(&mut self.slots)
            .into_values()
            .filter_map(|slot| slot.worker.into_inner().flatten())
            .collect();
        for worker in &workers {
            worker.closing.send_replace(true);
        }
        for worker in workers {
            let _ = worker.thread.join();
        }
    }
}

impl Slot {
    fn request_close(&self) -> Option<&Worker> {
        let worker = self.worker.get_or_init(|| None).as_ref()?;
        worker.closing.send_replace(true);
        Some(worker)
    }
}

impl Worker {
    fn start(slot: &Slot) -> Option<Self> {
        let (closing, shutdown) = watch::channel(false);
        let (updates, attempts) = watch::channel(None);
        let (completion, finished) = watch::channel(None);
        let binding = slot.binding.clone();
        let launch = slot.launch.clone();
        let thread = thread::Builder::new()
            .name("thalion-mcp-stdio".into())
            .spawn(move || {
                let clean = with_default(NoSubscriber::default(), || {
                    Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .is_ok_and(|runtime| {
                            runtime.block_on(Self::run(binding, launch, shutdown, updates))
                        })
                });
                completion.send_replace(Some(clean));
            })
            .ok()?;
        Some(Self {
            closing,
            attempts,
            finished,
            thread,
        })
    }

    async fn wait_for_cleanup(&self) -> bool {
        self.finished
            .clone()
            .wait_for(Option::is_some)
            .await
            .is_ok_and(|result| *result == Some(true))
    }

    async fn run(
        binding: DirectoryBinding,
        launch: StdioLaunch,
        mut closing: watch::Receiver<bool>,
        updates: watch::Sender<AttemptView>,
    ) -> bool {
        let mut restart = ProcessRestart::default();
        loop {
            if *closing.borrow() {
                return true;
            }
            let now = Instant::now();
            match restart.status(now) {
                RestartStatus::Waiting(delay) => {
                    tokio::select! {
                        biased;
                        _ = closing.wait_for(|closed| *closed) => return true,
                        () = sleep(delay) => continue,
                    }
                }
                RestartStatus::Ready => {}
                _ => return true,
            }
            let Some(attempt) = restart.try_start(now) else {
                return false;
            };
            let (snapshot, view) = watch::channel(DirectorySnapshot::Pending);
            updates.send_replace(Some(view));
            if let Ok(mut process) = launch.spawn() {
                if let Ok(pipes) = process.take_pipes() {
                    tokio::select! {
                        biased;
                        _ = closing.wait_for(|closed| *closed) => {},
                        _ = process.wait_for_exit() => {},
                        () = Self::discover(pipes, binding.clone(), &snapshot) => {},
                    }
                }
                DirectorySnapshot::invalidate(&snapshot);
                if process.stop().is_err() {
                    return false;
                }
            } else {
                DirectorySnapshot::invalidate(&snapshot);
            }
            restart.crashed(&attempt, Instant::now());
        }
    }

    async fn discover(
        pipes: StdioPipes,
        binding: DirectoryBinding,
        snapshot: &watch::Sender<DirectorySnapshot>,
    ) {
        let mut connection_state = snapshot.subscribe();
        let connection = timeout(
            DIRECTORY_TIMEOUT,
            DirectoryConnection::attach(pipes, binding, snapshot.clone()),
        )
        .await;
        let Ok(Some(connection)) = connection else {
            return;
        };
        let labels = tokio::select! {
            biased;
            _ = connection_state.wait_for(DirectorySnapshot::unavailable) => return,
            labels = connection.directory() => labels,
        };
        if let Some(labels) = labels {
            DirectorySnapshot::publish(snapshot, labels);
            let _ = connection_state
                .wait_for(DirectorySnapshot::unavailable)
                .await;
        }
    }
}
