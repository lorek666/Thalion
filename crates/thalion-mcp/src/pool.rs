use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
};

use tokio::{
    io::{AsyncRead, AsyncWrite},
    runtime::Builder,
    sync::watch,
    time::timeout,
};
use tracing::subscriber::{NoSubscriber, with_default};

use crate::{
    DirectoryBinding,
    connected::{DIRECTORY_TIMEOUT, DirectoryConnection},
    received::qualified_label,
};

pub(crate) enum DirectorySnapshot {
    Pending,
    Ready(Arc<[String]>),
    Unavailable,
}

impl DirectorySnapshot {
    fn unavailable(&self) -> bool {
        matches!(self, Self::Unavailable)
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
}

/// One lazy directory connection per locally authorized service.
///
/// Each slot shares one complete snapshot among observers. Closing the slot or
/// losing its transport invalidates its snapshot for the lifetime of this pool.
pub struct DirectoryPool<Open> {
    slots: BTreeMap<String, Slot>,
    open: Arc<Open>,
}

impl<Open, Attempt, Stream> DirectoryPool<Open>
where
    Open: Fn(String) -> Attempt + Send + Sync + 'static,
    Attempt: Future<Output = Option<Stream>>,
    Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    /// Register the host's service bindings. Reject duplicate identities and
    /// colliding labels before the host opens any streams.
    pub fn new(bindings: impl IntoIterator<Item = DirectoryBinding>, open: Open) -> Option<Self> {
        let mut slots = BTreeMap::new();
        let mut labels = BTreeSet::new();
        for binding in bindings {
            drop(binding.assembly()?);
            if !binding
                .known_tools
                .iter()
                .all(|tool| labels.insert(qualified_label(&binding.local_id, tool)))
            {
                return None;
            }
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
        })
    }

    /// Return locally labeled tools or `None` when the directory is unavailable.
    pub async fn directory(&self, local_id: &str) -> Option<Arc<[String]>> {
        let slot = self.slots.get(local_id)?;
        let worker = slot
            .worker
            .get_or_init(|| DirectoryWorker::start(slot.binding.clone(), self.open.clone()))
            .as_ref()?;
        let mut updates = worker.snapshot.subscribe();
        let mut finished = worker.finished.clone();
        let view = tokio::select! {
            _ = finished.wait_for(Option::is_some) => return None,
            view = updates.wait_for(|snapshot| !matches!(snapshot, DirectorySnapshot::Pending)) => view.ok()?,
        };
        match &*view {
            DirectorySnapshot::Ready(labels) => Some(labels.clone()),
            DirectorySnapshot::Pending | DirectorySnapshot::Unavailable => None,
        }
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

impl<Open> Drop for DirectoryPool<Open> {
    fn drop(&mut self) {
        for slot in self.slots.values() {
            if let Some(Some(worker)) = slot.worker.get() {
                DirectorySnapshot::invalidate(&worker.snapshot);
            }
        }
    }
}

impl DirectoryWorker {
    fn start<Open, Attempt, Stream>(binding: DirectoryBinding, open: Arc<Open>) -> Option<Self>
    where
        Open: Fn(String) -> Attempt + Send + Sync + 'static,
        Attempt: Future<Output = Option<Stream>>,
        Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (snapshot, _) = watch::channel(DirectorySnapshot::Pending);
        let (completion, finished) = watch::channel(None);
        let worker_snapshot = snapshot.clone();
        std::thread::Builder::new()
            .name("thalion-mcp-directory".into())
            .spawn(move || {
                let clean = with_default(NoSubscriber::default(), || {
                    Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .is_ok_and(|runtime| {
                            runtime.block_on(Self::discover(binding, open, &worker_snapshot))
                        })
                });
                DirectorySnapshot::invalidate(&worker_snapshot);
                completion.send_replace(Some(clean));
            })
            .ok()?;
        Some(Self { snapshot, finished })
    }

    async fn discover<Open, Attempt, Stream>(
        binding: DirectoryBinding,
        open: Arc<Open>,
        snapshot: &watch::Sender<DirectorySnapshot>,
    ) -> bool
    where
        Open: Fn(String) -> Attempt,
        Attempt: Future<Output = Option<Stream>>,
        Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut closure = snapshot.subscribe();
        let connection = tokio::select! {
            biased;
            _ = closure.wait_for(DirectorySnapshot::unavailable) => return true,
            connection = timeout(DIRECTORY_TIMEOUT, async {
                let stream = open(binding.local_id.clone()).await?;
                DirectoryConnection::attach(stream, binding, snapshot.clone()).await
            }) => connection.ok().flatten(),
        };
        let Some(connection) = connection else {
            return true;
        };
        let labels = tokio::select! {
            biased;
            _ = closure.wait_for(DirectorySnapshot::unavailable) => None,
            labels = connection.directory() => labels,
        };
        if let Some(labels) = labels {
            snapshot.send_if_modified(|current| {
                if !matches!(current, DirectorySnapshot::Pending) {
                    return false;
                }
                *current = DirectorySnapshot::Ready(labels.into());
                true
            });
            let _ = closure.wait_for(DirectorySnapshot::unavailable).await;
        } else {
            DirectorySnapshot::invalidate(snapshot);
        }
        connection.close().await
    }
}
