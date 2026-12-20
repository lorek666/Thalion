//! Job dispatch for host-approved public and authenticated HTTPS directories.
use crate::{McpRuntime, keyring_service_name, stdio_refresh::is_target_id};
use async_trait::async_trait;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::Arc,
};
use thalion_core::jobs::{JobExecution, JobHandler, JobKind, JobRunOutcome};

/// Resolves opaque job targets entirely in memory; no endpoint or credential enters jobs.
pub struct McpRuntimeRefreshJob {
    runtime: Arc<McpRuntime>,
    targets: BTreeMap<String, String>,
}

impl McpRuntimeRefreshJob {
    /// Bind unique canonical job targets to unique, valid local service IDs.
    pub fn new(
        runtime: Arc<McpRuntime>,
        targets: impl IntoIterator<Item = (String, String)>,
    ) -> Option<Self> {
        let mut mapped = BTreeMap::new();
        let mut services = BTreeSet::new();
        for (target, local_id) in targets {
            if !is_target_id(&target)
                || keyring_service_name(&local_id).is_err()
                || !services.insert(local_id.clone())
                || mapped.insert(target, local_id).is_some()
            {
                return None;
            }
        }
        (!mapped.is_empty()).then_some(Self {
            runtime,
            targets: mapped,
        })
    }
}

impl fmt::Debug for McpRuntimeRefreshJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpRuntimeRefreshJob")
            .field("target_count", &self.targets.len())
            .finish()
    }
}

#[async_trait]
impl JobHandler for McpRuntimeRefreshJob {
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
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return JobRunOutcome::Cancelled,
            result = self.runtime.refresh_directory_for_job(local_id, || execution.report_progress(0.5)) => result,
        };
        if cancel.is_cancelled() {
            return JobRunOutcome::Cancelled;
        }
        if result.is_err() {
            return JobRunOutcome::Failed;
        }
        execution.report_progress(1.0);
        JobRunOutcome::Succeeded
    }
}
