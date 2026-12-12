use std::{collections::BTreeSet, num::NonZeroUsize, time::Duration};

use rmcp::{
    RoleClient,
    model::{CallToolRequestParams, CallToolResult, PaginatedRequestParams},
    service::{RunningService, RxJsonRpcMessage, TxJsonRpcMessage, serve_client},
    transport::{Transport, async_rw::AsyncRwTransport},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, split},
    sync::watch,
    time::timeout,
};

use crate::{
    DirectoryUpdate, ReceivedDirectory, pool::DirectorySnapshot, received::qualified_label,
};

pub(crate) const DIRECTORY_TIMEOUT: Duration = Duration::from_secs(10);

/// The directory policy of a service that the native host already authorized.
#[derive(Clone)]
pub struct DirectoryBinding {
    /// Local identity used in display labels.
    pub local_id: String,
    /// Server version accepted for this local service binding.
    pub expected_version: String,
    /// Exact local tool labels eligible for discovery.
    pub known_tools: Vec<String>,
    /// Maximum directory pages in a read.
    pub page_limit: NonZeroUsize,
    /// Maximum cursor size in bytes.
    pub cursor_bytes: NonZeroUsize,
    /// Maximum incoming frame size in bytes.
    pub frame_bytes: NonZeroUsize,
}

impl DirectoryBinding {
    pub(crate) fn register_labels(&self, labels: &mut BTreeSet<String>) -> Option<()> {
        drop(self.assembly()?);
        self.known_tools
            .iter()
            .all(|tool| labels.insert(qualified_label(&self.local_id, tool)))
            .then_some(())
    }

    pub(crate) fn assembly(&self) -> Option<ReceivedDirectory<'_>> {
        let names: Vec<_> = self.known_tools.iter().map(String::as_str).collect();
        ReceivedDirectory::new(
            &self.local_id,
            &self.expected_version,
            &names,
            self.page_limit,
            self.cursor_bytes,
        )
    }
}

pub(crate) struct DirectoryConnection {
    binding: DirectoryBinding,
    client: RunningService<RoleClient, ()>,
}

impl DirectoryConnection {
    pub(crate) async fn attach(
        stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        binding: DirectoryBinding,
        snapshot: watch::Sender<DirectorySnapshot>,
    ) -> Option<Self> {
        let (read, write) = split(stream);
        let transport = AsyncRwTransport::<RoleClient, _, _>::new(read, write)
            .with_max_line_length(binding.frame_bytes.get());
        Self::attach_transport(transport, binding, snapshot).await
    }

    pub(crate) async fn attach_transport(
        inner: impl Transport<RoleClient> + 'static,
        binding: DirectoryBinding,
        snapshot: watch::Sender<DirectorySnapshot>,
    ) -> Option<Self> {
        let transport = DirectoryTransport { inner, snapshot };
        let client = serve_client((), transport).await.ok()?;
        let connection = Self { binding, client };
        if connection.reported_version().is_none() {
            connection.close().await;
            return None;
        }
        Some(connection)
    }

    pub(crate) async fn directory(&self) -> Option<Vec<String>> {
        timeout(DIRECTORY_TIMEOUT, self.list_pages()).await.ok()?
    }

    pub(crate) async fn call(&self, parameters: CallToolRequestParams) -> Option<CallToolResult> {
        self.client.call_tool(parameters).await.ok()
    }

    pub(crate) async fn close(self) -> bool {
        timeout(DIRECTORY_TIMEOUT, self.client.cancel())
            .await
            .is_ok_and(|joined| joined.is_ok())
    }

    fn reported_version(&self) -> Option<String> {
        let peer = self.client.peer_info()?;
        peer.capabilities.tools.as_ref()?;
        let server = peer.server_info.as_ref()?;
        (server.version == self.binding.expected_version).then(|| server.version.clone())
    }

    async fn list_pages(&self) -> Option<Vec<String>> {
        let mut assembly = self.binding.assembly()?;
        let mut parameters = None;
        loop {
            let page = self.client.list_tools(parameters).await.ok()?;
            let version = self.reported_version()?;
            let next_cursor = page
                .next_cursor
                .as_ref()
                .filter(|cursor| cursor.len() <= self.binding.cursor_bytes.get())
                .cloned();
            match assembly.accept(&self.binding.local_id, &version, page) {
                DirectoryUpdate::Pending(pending) => {
                    assembly = pending;
                    parameters =
                        Some(PaginatedRequestParams::default().with_cursor(Some(next_cursor?)));
                }
                DirectoryUpdate::Complete(labels) => return Some(labels),
                DirectoryUpdate::Unavailable => return None,
            }
        }
    }
}

struct DirectoryTransport<T> {
    inner: T,
    snapshot: watch::Sender<DirectorySnapshot>,
}

impl<T: Transport<RoleClient>> Transport<RoleClient> for DirectoryTransport<T> {
    type Error = T::Error;

    fn send(
        &mut self,
        message: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let pending = self.inner.send(message);
        let snapshot = self.snapshot.clone();
        async move {
            let result = pending.await;
            if result.is_err() {
                DirectorySnapshot::invalidate(&snapshot);
            }
            result
        }
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleClient>> {
        let message = self.inner.receive().await;
        if message.is_none() {
            DirectorySnapshot::invalidate(&self.snapshot);
        }
        message
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        DirectorySnapshot::invalidate(&self.snapshot);
        self.inner.close().await
    }
}

impl<T> Drop for DirectoryTransport<T> {
    fn drop(&mut self) {
        DirectorySnapshot::invalidate(&self.snapshot);
    }
}
