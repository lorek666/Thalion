use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use thalion_core::jobs::{JobExecution, JobHandler, JobKind, JobRunOutcome};

use crate::StdioDirectoryPool;

/// Refreshes host-approved public stdio directories through the shared worker pool.
pub struct PublicMcpRefreshJob {
    pool: Arc<StdioDirectoryPool>,
    targets: BTreeMap<String, String>,
}

impl PublicMcpRefreshJob {
    /// Create a handler for unique host targets mapped to public service IDs.
    pub fn new(
        pool: Arc<StdioDirectoryPool>,
        targets: impl IntoIterator<Item = (String, String)>,
    ) -> Option<Self> {
        let mut mapped = BTreeMap::new();
        let mut services = BTreeSet::new();
        for (target, local_id) in targets {
            if !is_target_id(&target)
                || !pool.has_public_cache_slot(&local_id)
                || !services.insert(local_id.clone())
                || mapped.insert(target, local_id).is_some()
            {
                return None;
            }
        }
        if mapped.is_empty() {
            return None;
        }
        Some(Self {
            pool,
            targets: mapped,
        })
    }
}

#[async_trait]
impl JobHandler for PublicMcpRefreshJob {
    async fn run(&self, execution: JobExecution) -> JobRunOutcome {
        if execution.kind() != JobKind::McpRefresh {
            return JobRunOutcome::Failed;
        }
        let Some(local_id) = self.targets.get(&execution.target().to_string()) else {
            return JobRunOutcome::Failed;
        };
        let cancel = execution.cancel_token();
        if cancel.is_cancelled() {
            return JobRunOutcome::Cancelled;
        }
        let Some(labels) = (tokio::select! {
            biased;
            () = cancel.cancelled() => return JobRunOutcome::Cancelled,
            directory = self.pool.refresh_directory(local_id, || execution.report_progress(0.5)) => directory,
        }) else {
            return JobRunOutcome::Failed;
        };
        // A live directory remains usable on cache I/O errors, but refresh jobs
        // succeed only when the future-window snapshot can be read back.
        let persisted = tokio::select! {
            biased;
            () = cancel.cancelled() => return JobRunOutcome::Cancelled,
            snapshot = self.pool.cached_public_directory(local_id) => snapshot,
        };
        if !persisted.is_some_and(|snapshot| snapshot.as_ref() == labels.as_ref()) {
            return JobRunOutcome::Failed;
        }
        execution.report_progress(1.0);
        JobRunOutcome::Succeeded
    }
}

pub(crate) fn is_target_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes.next().is_some_and(|first| (b'0'..=b'7').contains(&first))
        && value.len() == 26
        && bytes.all(|byte| {
            matches!(byte, b'0'..=b'9' | b'A'..=b'H' | b'J'..=b'K' | b'M'..=b'N' | b'P'..=b'T' | b'V'..=b'Z')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap as Environment, num::NonZeroUsize, path::PathBuf};
    use thalion_core::tool::new_tool_id;

    use crate::{DirectoryBinding, StdioLaunch};

    #[test]
    fn accepts_unique_targets_only_for_configured_public_slots() {
        let root = std::env::temp_dir();
        let bindings = ["public", "private"].map(|local_id| {
            (
                DirectoryBinding {
                    local_id: local_id.into(),
                    expected_version: "1".into(),
                    known_tools: vec!["lookup".into()],
                    page_limit: NonZeroUsize::new(1).unwrap(),
                    cursor_bytes: NonZeroUsize::new(1).unwrap(),
                    frame_bytes: NonZeroUsize::new(1024).unwrap(),
                },
                StdioLaunch {
                    executable: PathBuf::from("unused-fixture"),
                    args: Vec::new(),
                    directory: root.clone(),
                    environment: Environment::new(),
                },
            )
        });
        let pool = Arc::new(
            StdioDirectoryPool::new(bindings)
                .unwrap()
                .with_public_cache(&root, &["public"])
                .unwrap(),
        );
        let first = new_tool_id();
        let second = new_tool_id();

        assert!(
            PublicMcpRefreshJob::new(pool.clone(), [(first.clone(), "private".into())]).is_none()
        );
        assert!(
            PublicMcpRefreshJob::new(
                pool.clone(),
                [(first.clone(), "public".into()), (first, "public".into())]
            )
            .is_none()
        );
        assert!(
            PublicMcpRefreshJob::new(
                pool.clone(),
                [(new_tool_id(), "public".into()), (second, "public".into())]
            )
            .is_none()
        );
        assert!(PublicMcpRefreshJob::new(pool, [(new_tool_id(), "public".into())]).is_some());
    }

    #[test]
    fn rejects_empty_and_noncanonical_target_mappings() {
        let root = std::env::temp_dir();
        let pool = Arc::new(
            StdioDirectoryPool::new([(
                DirectoryBinding {
                    local_id: "public".into(),
                    expected_version: "1".into(),
                    known_tools: vec!["lookup".into()],
                    page_limit: NonZeroUsize::new(1).unwrap(),
                    cursor_bytes: NonZeroUsize::new(1).unwrap(),
                    frame_bytes: NonZeroUsize::new(1024).unwrap(),
                },
                StdioLaunch {
                    executable: PathBuf::from("unused-fixture"),
                    args: Vec::new(),
                    directory: root.clone(),
                    environment: Environment::new(),
                },
            )])
            .unwrap()
            .with_public_cache(&root, &["public"])
            .unwrap(),
        );

        assert!(PublicMcpRefreshJob::new(pool.clone(), []).is_none());
        assert!(
            PublicMcpRefreshJob::new(
                pool,
                [("01arz3ndektsv4rrffq69g5fav".into(), "public".into())]
            )
            .is_none()
        );
    }

    #[test]
    fn rejects_non_ulid_target_strings() {
        let root = std::env::temp_dir();
        let pool = Arc::new(
            StdioDirectoryPool::new([(
                DirectoryBinding {
                    local_id: "public".into(),
                    expected_version: "1".into(),
                    known_tools: vec!["lookup".into()],
                    page_limit: NonZeroUsize::new(1).unwrap(),
                    cursor_bytes: NonZeroUsize::new(1).unwrap(),
                    frame_bytes: NonZeroUsize::new(1024).unwrap(),
                },
                StdioLaunch {
                    executable: PathBuf::from("unused-fixture"),
                    args: Vec::new(),
                    directory: root.clone(),
                    environment: Environment::new(),
                },
            )])
            .unwrap()
            .with_public_cache(&root, &["public"])
            .unwrap(),
        );
        assert!(
            PublicMcpRefreshJob::new(pool, [("not-a-target".into(), "public".into())]).is_none()
        );
    }
}
