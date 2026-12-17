use std::{
    collections::{BTreeMap, BTreeSet},
    pin::Pin,
    sync::{Arc, OnceLock},
    time::Duration,
};

use serde_json::Value;
use thalion_tools::ToolRegistry;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    runtime::Builder,
    sync::{mpsc, watch},
    time::timeout,
};
use tracing::subscriber::{NoSubscriber, with_default};

use crate::{
    DirectoryBinding,
    calls::{self, DEFAULT_CALL_TIMEOUT},
    connected::{DIRECTORY_TIMEOUT, DirectoryConnection},
    received::qualified_label,
};

mod authenticated;
pub use authenticated::AuthenticatedHttpPool;
type Persist = dyn Fn(&DirectoryBinding, Option<Vec<String>>) -> bool + Send + Sync;

pub(crate) enum DirectorySnapshot {
    Pending,
    Ready(Arc<[String]>),
    Unavailable,
    // Sticky across ordinary transport invalidation, including session teardown.
    Rejected,
}

impl DirectorySnapshot {
    pub(crate) fn unavailable(&self) -> bool {
        matches!(self, Self::Unavailable | Self::Rejected)
    }

    pub(crate) async fn wait_until_unavailable(receiver: &mut watch::Receiver<Self>) {
        drop(receiver.wait_for(Self::unavailable).await);
    }

    pub(crate) fn publish(sender: &watch::Sender<Self>, labels: Vec<String>) {
        sender.send_if_modified(|snapshot| {
            if !matches!(snapshot, Self::Pending) {
                return false;
            }
            *snapshot = Self::Ready(labels.into());
            true
        });
    }

    pub(crate) fn invalidate(sender: &watch::Sender<Self>) {
        sender.send_if_modified(|snapshot| {
            if snapshot.unavailable() {
                return false;
            }
            *snapshot = Self::Unavailable;
            true
        });
    }
}

struct Slot {
    binding: DirectoryBinding,
    worker: OnceLock<Option<DirectoryWorker>>,
}

struct DirectoryWorker {
    snapshot: watch::Sender<DirectorySnapshot>,
    finished: watch::Receiver<Option<bool>>,
    calls: Option<calls::CallPort>,
}

/// One lazy directory connection per locally authorized service.
///
/// Each slot shares one complete snapshot among observers. Closing the slot or
/// losing its transport invalidates its snapshot for the lifetime of this pool.
pub struct DirectoryPool {
    slots: BTreeMap<String, Slot>,
    open: Arc<Connector>,
    call_timeout: Option<Duration>,
    persist: Option<Arc<Persist>>,
}

type ConnectAttempt = Pin<Box<dyn Future<Output = Option<DirectoryConnection>> + Send>>;
type Connector =
    dyn Fn(DirectoryBinding, watch::Sender<DirectorySnapshot>) -> ConnectAttempt + Send + Sync;

impl DirectoryPool {
    /// Register the host's service bindings. Reject duplicate identities and
    /// colliding labels before the host opens any streams.
    pub fn new<Open, Attempt, Stream>(
        bindings: impl IntoIterator<Item = DirectoryBinding>,
        open: Open,
    ) -> Option<Self>
    where
        Open: Fn(String) -> Attempt + Send + Sync + 'static,
        Attempt: Future<Output = Option<Stream>> + Send + 'static,
        Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        Self::with_connector(bindings, None, move |binding, snapshot| {
            let pending = open(binding.local_id.clone());
            Box::pin(
                async move { DirectoryConnection::attach(pending.await?, binding, snapshot).await },
            )
        })
    }

    pub(crate) fn with_connector(
        bindings: impl IntoIterator<Item = DirectoryBinding>,
        call_timeout: Option<Duration>,
        open: impl Fn(DirectoryBinding, watch::Sender<DirectorySnapshot>) -> ConnectAttempt
        + Send
        + Sync
        + 'static,
    ) -> Option<Self> {
        let mut slots = BTreeMap::new();
        let mut labels = BTreeSet::new();
        for binding in bindings {
            binding.register_labels(&mut labels)?;
            let entry = slots.entry(binding.local_id.clone());
            match entry {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(Slot {
                        binding,
                        worker: OnceLock::new(),
                    });
                }
                std::collections::btree_map::Entry::Occupied(_) => return None,
            }
        }
        Some(Self {
            slots,
            open: Arc::new(open),
            call_timeout,
            persist: None,
        })
    }

    /// Set the deadline for approved calls before an HTTPS slot is opened.
    pub fn with_https_call_timeout(mut self, deadline: Duration) -> Option<Self> {
        if self.call_timeout.is_none()
            || deadline.is_zero()
            || deadline > DEFAULT_CALL_TIMEOUT
            || self.slots.values().any(|slot| slot.worker.get().is_some())
        {
            return None;
        }
        self.call_timeout = Some(deadline);
        Some(self)
    }

    /// Register a vetted HTTPS tool using the host's local, path-free schema.
    /// The schema must exclude file paths, commands and arbitrary URLs.
    /// Registration is bound to the live connection and does not approve calls.
    pub async fn register_https_tool(
        &self,
        registry: &mut ToolRegistry,
        local_id: &str,
        remote_name: &str,
        schema: Value,
    ) -> Result<(), String> {
        if self.call_timeout.is_none() {
            return Err("mcp_unavailable".into());
        }
        let label = qualified_label(local_id, remote_name);
        let worker = self.worker(local_id).ok_or("mcp_unavailable")?;
        let port = worker.calls.clone().ok_or("mcp_unavailable")?;
        let labels = worker.directory().await.ok_or("mcp_unavailable")?;
        if labels.binary_search(&label).is_err() {
            return Err("mcp_tool_not_discovered".into());
        }
        calls::register(registry, label, remote_name.to_owned(), schema, port)
    }

    /// Return locally labeled tools or `None` when the directory is unavailable.
    pub async fn directory(&self, local_id: &str) -> Option<Arc<[String]>> {
        self.worker(local_id)?.directory().await
    }

    fn worker(&self, local_id: &str) -> Option<&DirectoryWorker> {
        let slot = self.slots.get(local_id)?;
        slot.worker
            .get_or_init(|| {
                DirectoryWorker::start(
                    slot.binding.clone(),
                    self.open.clone(),
                    self.call_timeout,
                    self.persist.clone(),
                )
            })
            .as_ref()
    }

    /// Invalidate a known slot and wait for its worker to finish closing.
    pub async fn close(&self, local_id: &str) -> bool {
        let Some(slot) = self.slots.get(local_id) else {
            return false;
        };
        let Some(worker) = slot.worker.get_or_init(|| None) else {
            return true;
        };
        DirectorySnapshot::invalidate(&worker.snapshot);
        let mut finished = worker.finished.clone();
        finished
            .wait_for(Option::is_some)
            .await
            .is_ok_and(|result| *result == Some(true))
    }
}

impl Drop for DirectoryPool {
    fn drop(&mut self) {
        for slot in self.slots.values() {
            if let Some(Some(worker)) = slot.worker.get() {
                DirectorySnapshot::invalidate(&worker.snapshot);
            }
        }
    }
}

impl DirectoryWorker {
    async fn directory(&self) -> Option<Arc<[String]>> {
        let mut updates = self.snapshot.subscribe();
        let mut finished = self.finished.clone();
        let view = tokio::select! {
            _ = finished.wait_for(Option::is_some) => return None,
            view = updates.wait_for(|snapshot| !matches!(snapshot, DirectorySnapshot::Pending)) => view.ok()?,
        };
        match &*view {
            DirectorySnapshot::Ready(labels) => Some(labels.clone()),
            DirectorySnapshot::Pending
            | DirectorySnapshot::Unavailable
            | DirectorySnapshot::Rejected => None,
        }
    }

    fn start(
        binding: DirectoryBinding,
        open: Arc<Connector>,
        call_timeout: Option<Duration>,
        persist: Option<Arc<Persist>>,
    ) -> Option<Self> {
        let (snapshot, _) = watch::channel(DirectorySnapshot::Pending);
        let (completion, finished) = watch::channel(None);
        let (calls, work, cleaned) = match call_timeout {
            Some(deadline) => {
                let (port, requests, cleaned) = calls::channel(deadline);
                (Some(port), Some(requests), Some(cleaned))
            }
            None => (None, None, None),
        };
        let worker_snapshot = snapshot.clone();
        std::thread::Builder::new()
            .name("thalion-mcp-directory".into())
            .spawn(move || {
                let (clean, discovery_failed) = with_default(NoSubscriber::default(), || {
                    Builder::new_current_thread().enable_all().build().map_or(
                        (false, false),
                        |runtime| {
                            let result = runtime.block_on(Self::run(
                                &binding,
                                open,
                                &worker_snapshot,
                                work,
                                &persist,
                            ));
                            runtime.shutdown_timeout(Duration::from_millis(100));
                            result
                        },
                    )
                });
                DirectorySnapshot::invalidate(&worker_snapshot);
                // This thread owns the worker. All writes and HTTP teardown have
                // finished, including any late rejection of a session DELETE.
                let rejected = matches!(*worker_snapshot.borrow(), DirectorySnapshot::Rejected);
                let cleared = !(discovery_failed || rejected)
                    || persist.is_none_or(|persist| persist(&binding, None));
                let clean = clean && cleared;
                if let Some(cleaned) = cleaned {
                    cleaned.send_replace(Some(clean));
                }
                completion.send_replace(Some(clean));
            })
            .ok()?;
        Some(Self {
            snapshot,
            finished,
            calls,
        })
    }

    async fn run(
        binding: &DirectoryBinding,
        open: Arc<Connector>,
        snapshot: &watch::Sender<DirectorySnapshot>,
        work: Option<mpsc::Receiver<calls::Call>>,
        persist: &Option<Arc<Persist>>,
    ) -> (bool, bool) {
        let mut closure = snapshot.subscribe();
        let connection = tokio::select! {
            biased;
            () = DirectorySnapshot::wait_until_unavailable(&mut closure) => return (true, false),
            connection = timeout(DIRECTORY_TIMEOUT, open(binding.clone(), snapshot.clone())) => connection.ok().flatten(),
        };
        let Some(connection) = connection else {
            return (true, true);
        };
        let labels = tokio::select! {
            biased;
            () = DirectorySnapshot::wait_until_unavailable(&mut closure) => return (connection.close().await, false),
            labels = connection.directory() => labels,
        };
        let discovery_failed = labels.is_none();
        if let Some(labels) = labels {
            Self::persist(persist, binding, labels.clone()).await;
            DirectorySnapshot::publish(snapshot, labels);
            if let Some(mut requests) = work {
                tokio::select! {
                    biased;
                    () = DirectorySnapshot::wait_until_unavailable(&mut closure) => {},
                    _ = calls::serve(&connection, &mut requests) => {},
                }
            } else {
                DirectorySnapshot::wait_until_unavailable(&mut closure).await;
            }
        }
        DirectorySnapshot::invalidate(snapshot);
        (connection.close().await, discovery_failed)
    }

    async fn persist(
        persist: &Option<Arc<Persist>>,
        binding: &DirectoryBinding,
        labels: Vec<String>,
    ) {
        let (Some(persist), binding) = (persist.clone(), binding.clone()) else {
            return;
        };
        let _ = tokio::task::spawn_blocking(move || persist(&binding, Some(labels))).await;
    }
}
