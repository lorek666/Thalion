use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde_json::Value;
use thalion_tools::ToolRegistry;
use tokio::{
    runtime::Builder,
    sync::{mpsc, watch},
    time::{sleep, timeout},
};
use tracing::subscriber::{NoSubscriber, with_default};

use crate::{
    DirectoryBinding, ProcessRestart, RestartStatus, StdioLaunch, StdioPipes,
    calls::{self, DEFAULT_CALL_TIMEOUT},
    connected::{DIRECTORY_TIMEOUT, DirectoryConnection},
    pool::DirectorySnapshot,
    received::qualified_label,
    stdio_cache,
};

/// Directories and approved calls for locally authorized stdio services.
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
    call_timeout: Duration,
    closed: AtomicBool,
    worker: OnceLock<Option<Worker>>,
}

#[derive(Clone)]
struct Attempt {
    snapshot: watch::Receiver<DirectorySnapshot>,
    calls: calls::CallPort,
}

struct Worker {
    closing: watch::Sender<bool>,
    attempts: watch::Receiver<Option<Attempt>>,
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
                call_timeout: DEFAULT_CALL_TIMEOUT,
                closed: AtomicBool::new(false),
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

    /// Set the deadline for calls to one service before the pool starts using it.
    pub fn with_call_timeout(mut self, local_id: &str, deadline: Duration) -> Option<Self> {
        let slot = self.slots.get_mut(local_id)?;
        if deadline.is_zero() || deadline > DEFAULT_CALL_TIMEOUT || slot.worker.get().is_some() {
            return None;
        }
        slot.call_timeout = deadline;
        Some(self)
    }

    /// Take a display snapshot, refreshing in the background if cached labels were available.
    /// Keep the returned snapshot for the current context window.
    pub async fn initial_directory(&self, local_id: &str) -> Option<StdioDirectoryView> {
        let slot = self.slots.get(local_id)?;
        if let Some(home) = slot.public_cache.clone()
            && let Some(labels) = stdio_cache::load(home, slot.binding.clone()).await
        {
            slot.worker()?;
            return slot.cached_view(labels);
        }
        self.directory(local_id).await.map(StdioDirectoryView::Live)
    }

    /// Read cached public labels without creating or starting a native worker.
    /// The returned snapshot remains unchanged after later refreshes.
    pub async fn cached_public_directory(&self, local_id: &str) -> Option<Arc<[String]>> {
        let slot = self.slots.get(local_id)?;
        if slot.is_closed() {
            return None;
        }
        let home = slot.public_cache.clone()?;
        let labels = stdio_cache::load(home, slot.binding.clone()).await?;
        (!slot.is_closed()).then(|| labels.into())
    }

    pub(crate) fn has_public_cache_slot(&self, local_id: &str) -> bool {
        self.slots
            .get(local_id)
            .is_some_and(|slot| slot.public_cache.is_some())
    }

    /// Return a complete current directory, waiting through bounded restart attempts.
    pub async fn directory(&self, local_id: &str) -> Option<Arc<[String]>> {
        self.live_directory(local_id, || {})
            .await
            .map(|(labels, _)| labels)
    }

    pub(crate) async fn refresh_directory(
        &self,
        local_id: &str,
        on_started: impl FnOnce(),
    ) -> Option<Arc<[String]>> {
        self.live_directory(local_id, on_started)
            .await
            .map(|(labels, _)| labels)
    }

    /// Register a vetted, path-free tool using its locally defined argument schema.
    /// The registration is valid only for the live connection that discovered it.
    /// The host must supply a contract with no file, command, or arbitrary URL inputs.
    pub async fn register_tool(
        &self,
        registry: &mut ToolRegistry,
        local_id: &str,
        remote_name: &str,
        schema: Value,
    ) -> Result<(), String> {
        let label = qualified_label(local_id, remote_name);
        let (labels, port) = self
            .live_directory(local_id, || {})
            .await
            .ok_or("mcp_unavailable")?;
        if labels.binary_search(&label).is_err() {
            return Err("mcp_tool_not_discovered".into());
        }
        calls::register(registry, label, remote_name.to_owned(), schema, port)
    }

    async fn live_directory(
        &self,
        local_id: &str,
        on_started: impl FnOnce(),
    ) -> Option<(Arc<[String]>, calls::CallPort)> {
        let slot = self.slots.get(local_id)?;
        let worker = slot.worker()?;
        if slot.is_closed() {
            return None;
        }
        on_started();
        let mut closing = worker.closing.subscribe();
        let mut attempts = worker.attempts.clone();
        loop {
            let current = attempts.borrow_and_update().clone();
            if let Some(Attempt {
                mut snapshot,
                calls,
            }) = current
            {
                tokio::select! {
                    biased;
                    _ = closing.wait_for(|closed| *closed) => return None,
                    next = attempts.changed() => { next.ok()?; continue; }
                    result = snapshot.wait_for(|value| !matches!(value, DirectorySnapshot::Pending)) => {
                        if let Ok(result) = result
                            && let DirectorySnapshot::Ready(labels) = &*result
                        {
                            return Some((labels.clone(), calls));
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
    fn cached_view(&self, labels: Vec<String>) -> Option<StdioDirectoryView> {
        (!self.is_closed()).then(|| StdioDirectoryView::Cached(labels.into()))
    }

    fn worker(&self) -> Option<&Worker> {
        self.worker
            .get_or_init(|| {
                if self.is_closed() {
                    None
                } else {
                    Worker::start(self)
                }
            })
            .as_ref()
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
            || self
                .worker
                .get()
                .and_then(Option::as_ref)
                .is_some_and(|worker| *worker.closing.borrow())
    }

    fn request_close(&self) -> Option<&Worker> {
        self.closed.store(true, Ordering::Release);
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
        let call_timeout = slot.call_timeout;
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
                                call_timeout,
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
        call_timeout: Duration,
        mut closing: watch::Receiver<bool>,
        updates: watch::Sender<Option<Attempt>>,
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
            let (port, requests, cleaned) = calls::channel(call_timeout);
            updates.send_replace(Some(Attempt {
                snapshot: view,
                calls: port,
            }));
            let mut clean = true;
            let mut interrupted = false;
            if let Ok(mut process) = launch.spawn() {
                if let Ok(pipes) = process.take_pipes() {
                    tokio::select! {
                        biased;
                        _ = closing.wait_for(|closed| *closed) => {},
                        _ = process.wait_for_exit() => {},
                        stopped = Self::discover(pipes, &binding, public_cache.as_deref(), &snapshot, requests) => interrupted = stopped,
                    }
                }
                DirectorySnapshot::invalidate(&snapshot);
                clean = process.stop().is_ok();
            } else {
                DirectorySnapshot::invalidate(&snapshot);
            }
            cleaned.send_replace(Some(clean));
            if !clean {
                return false;
            }
            let now = Instant::now();
            if interrupted {
                restart.interrupted(&attempt, now);
            } else {
                restart.crashed(&attempt, now);
            }
        }
    }

    async fn discover(
        pipes: StdioPipes,
        binding: &DirectoryBinding,
        public_cache: Option<&Path>,
        snapshot: &watch::Sender<DirectorySnapshot>,
        mut requests: mpsc::Receiver<calls::Call>,
    ) -> bool {
        let mut connection_state = snapshot.subscribe();
        let connection = timeout(
            DIRECTORY_TIMEOUT,
            DirectoryConnection::attach(pipes, binding.clone(), snapshot.clone()),
        )
        .await;
        let Ok(Some(connection)) = connection else {
            return false;
        };
        let labels = tokio::select! {
            biased;
            _ = connection_state.wait_for(DirectorySnapshot::unavailable) => return false,
            labels = connection.directory() => labels,
        };
        if let Some(labels) = labels {
            if let Some(home) = public_cache {
                stdio_cache::save(home, binding, &labels);
            }
            DirectorySnapshot::publish(snapshot, labels);
            return tokio::select! {
                biased;
                _ = connection_state.wait_for(DirectorySnapshot::unavailable) => false,
                stopped = calls::serve(&connection, &mut requests) => stopped,
            };
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_view_respects_atomic_close_before_worker_notification() {
        let (closing, _) = watch::channel(false);
        let (_, attempts) = watch::channel(None);
        let (_, finished) = watch::channel(None);
        let worker = Worker {
            closing,
            attempts,
            finished,
            thread: thread::spawn(|| {}),
        };
        let root = std::env::temp_dir();
        let slot = Slot {
            binding: DirectoryBinding {
                local_id: "public".into(),
                expected_version: "1".into(),
                known_tools: vec!["lookup".into()],
                page_limit: std::num::NonZeroUsize::new(1).unwrap(),
                cursor_bytes: std::num::NonZeroUsize::new(1).unwrap(),
                frame_bytes: std::num::NonZeroUsize::new(1024).unwrap(),
            },
            launch: StdioLaunch {
                executable: PathBuf::from("unused-fixture"),
                args: Vec::new(),
                directory: root,
                environment: BTreeMap::new(),
            },
            public_cache: None,
            call_timeout: DEFAULT_CALL_TIMEOUT,
            closed: AtomicBool::new(true),
            worker: OnceLock::new(),
        };
        assert!(slot.worker.set(Some(worker)).is_ok());

        assert!(slot.cached_view(vec!["public__lookup".into()]).is_none());
    }
}
