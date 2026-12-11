use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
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
    stdio_cache,
};

/// Read-only directories for locally authorized stdio services.
/// Each service owns one lazy worker and can retry only after cleanup.
pub struct StdioDirectoryPool {
    slots: BTreeMap<String, Slot>,
}

/// A complete display snapshot for one view. Its labels carry no tool authorization.
#[derive(Debug)]
pub enum StdioDirectoryView {
    /// Cached labels, with a refresh in the existing native worker.
    Cached(Arc<[String]>),
    /// Labels from the service's current complete response.
    Live(Arc<[String]>),
}

struct Slot {
    binding: DirectoryBinding,
    launch: StdioLaunch,
    public_cache: Option<PathBuf>,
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
                public_cache: None,
                worker: OnceLock::new(),
            });
        }
        Some(Self { slots })
    }

    /// Enable on-disk display caching for explicitly known public, unauthenticated slots.
    /// Call during construction before using or closing any slot. The home belongs to the host.
    pub fn with_public_cache(mut self, home: &Path, public_services: &[&str]) -> Option<Self> {
        if !home.is_absolute() || self.slots.values().any(|slot| slot.worker.get().is_some()) {
            return None;
        }
        for service in public_services {
            self.slots.get_mut(*service)?.public_cache = Some(home.to_owned());
        }
        Some(self)
    }

    /// Take a display snapshot, refreshing in the background if cached labels were available.
    /// Keep the returned snapshot for the current context window.
    pub async fn initial_directory(&self, local_id: &str) -> Option<StdioDirectoryView> {
        let slot = self.slots.get(local_id)?;
        if let Some(home) = slot.public_cache.clone()
            && let Some(labels) = stdio_cache::load(home, slot.binding.clone()).await
        {
            let worker = slot.worker.get_or_init(|| Worker::start(slot)).as_ref()?;
            return (!*worker.closing.borrow()).then(|| StdioDirectoryView::Cached(labels.into()));
        }
        self.directory(local_id).await.map(StdioDirectoryView::Live)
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

    /// Disable a public slot, wait for its worker, and forget its saved display labels.
    pub async fn forget_public_directory(&self, local_id: &str) -> bool {
        let Some(home) = self
            .slots
            .get(local_id)
            .and_then(|slot| slot.public_cache.clone())
        else {
            return false;
        };
        self.close(local_id).await && stdio_cache::remove(home, local_id.to_owned()).await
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
        let public_cache = slot.public_cache.clone();
        let thread = thread::Builder::new()
            .name("thalion-mcp-stdio".into())
            .spawn(move || {
                let clean = with_default(NoSubscriber::default(), || {
                    Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .is_ok_and(|runtime| {
                            runtime.block_on(Self::run(
                                binding,
                                launch,
                                public_cache,
                                shutdown,
                                updates,
                            ))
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
        public_cache: Option<PathBuf>,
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
                        () = Self::discover(pipes, &binding, public_cache.as_deref(), &snapshot) => {},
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
        binding: &DirectoryBinding,
        public_cache: Option<&Path>,
        snapshot: &watch::Sender<DirectorySnapshot>,
    ) {
        let mut connection_state = snapshot.subscribe();
        let connection = timeout(
            DIRECTORY_TIMEOUT,
            DirectoryConnection::attach(pipes, binding.clone(), snapshot.clone()),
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
            if let Some(home) = public_cache {
                stdio_cache::save(home, binding, &labels);
            }
            DirectorySnapshot::publish(snapshot, labels);
            let _ = connection_state
                .wait_for(DirectorySnapshot::unavailable)
                .await;
        }
    }
}
