use std::{collections::BTreeSet, num::NonZeroUsize};

use rmcp::model::ListToolsResult;

/// A single, in-memory directory assembly. Dropping this value discards the
/// incomplete names and cursors; there are no callbacks, requests or observers.
#[must_use]
pub struct ReceivedDirectory<'a> {
    service: &'a str,
    revision: &'a str,
    allowed: BTreeSet<&'a str>,
    names: BTreeSet<&'a str>,
    cursors: BTreeSet<String>,
    pages_left: NonZeroUsize,
    max_cursor_bytes: NonZeroUsize,
}

/// Passive presentation data only. Pending never exposes a partial snapshot.
#[must_use]
pub enum DirectoryUpdate<'a> {
    /// Accept another already-received page, or drop the assembly.
    Pending(ReceivedDirectory<'a>),
    /// Sorted local display labels; an empty vector means a known empty result.
    Complete(Vec<String>),
    /// No complete result exists for this assembly.
    Unavailable,
}

impl<'a> ReceivedDirectory<'a> {
    /// Supply the display identity, expected revision, and known names from one
    /// local binding. Constructing a projection does *not* register, enable, or
    /// authenticate a service. No service list or default budget is built in.
    pub fn new(
        service: &'a str,
        revision: &'a str,
        known: &[&'a str],
        max_pages: NonZeroUsize,
        max_cursor_bytes: NonZeroUsize,
    ) -> Option<Self> {
        if service.is_empty() || revision.is_empty() {
            return None;
        }
        let mut allowed = BTreeSet::new();
        for &name in known {
            if name.is_empty() || !allowed.insert(name) {
                return None;
            }
        }
        Some(Self {
            service,
            revision,
            allowed,
            names: BTreeSet::new(),
            cursors: BTreeSet::new(),
            pages_left: max_pages,
            max_cursor_bytes,
        })
    }

    /// Consume one already-decoded response. The caller supplies its independently
    /// associated local service ID and the observed revision. Equality rejects
    /// disagreements; it cannot authenticate the provenance of a response.
    ///
    /// Only known local names survive projection. Limits bound retained assembly
    /// state, not upstream decoding or transport buffers. Nothing here sends a
    /// continuation request.
    pub fn accept(
        mut self,
        local_service: &str,
        reported_revision: &str,
        page: ListToolsResult,
    ) -> DirectoryUpdate<'a> {
        if local_service != self.service
            || reported_revision != self.revision
            || page.result_type.as_ref().is_some_and(|v| !v.is_complete())
        {
            return DirectoryUpdate::Unavailable;
        }
        for tool in page.tools {
            let Some(&local_name) = self.allowed.get(tool.name.as_ref()) else {
                return DirectoryUpdate::Unavailable;
            };
            if !self.names.insert(local_name) {
                return DirectoryUpdate::Unavailable;
            }
        }
        if let Some(cursor) = page.next_cursor {
            let Some(pages_left) = NonZeroUsize::new(self.pages_left.get() - 1) else {
                return DirectoryUpdate::Unavailable;
            };
            if cursor.len() > self.max_cursor_bytes.get() || !self.cursors.insert(cursor) {
                return DirectoryUpdate::Unavailable;
            }
            self.pages_left = pages_left;
            return DirectoryUpdate::Pending(self);
        }
        DirectoryUpdate::Complete(
            self.names
                .into_iter()
                .map(|name| qualified_label(self.service, name))
                .collect(),
        )
    }
}

pub(crate) fn qualified_label(service: &str, tool: &str) -> String {
    format!("{service}__{tool}")
}
