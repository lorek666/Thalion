//! Exercise the real queue lifecycle without starting any external service.
use std::{path::PathBuf, time::SystemTime};

use anyhow::ensure;
use thalion_core::store::{JobKind, JobOutcome, JobQueue};
use thalion_core::tool::new_tool_id;

pub(super) const ID: &str = "z13-job-recovery";

pub(super) async fn recover(home: PathBuf, output: PathBuf) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let now = SystemTime::UNIX_EPOCH.into();
        let mut queue = JobQueue::open_at(&home)?;
        let id = queue.enqueue(JobKind::McpRefresh, new_tool_id().parse()?, now)?;
        queue.enqueue(JobKind::Scheduled, new_tool_id().parse()?, now)?;
        let previous = queue
            .claim()?
            .ok_or_else(|| anyhow::anyhow!("Missing first claim"))?;
        ensure!(previous.id == id && queue.report(&previous, 0.25)?);
        // Simulate an interruption without a graceful shutdown.
        drop(queue);
        let mut queue = JobQueue::open_at(&home)?;
        let reopened = queue.list()?;
        let started_automatically = queue.claim()?.is_some();
        ensure!(queue.resume(id)?);
        let resumed = queue
            .claim()?
            .ok_or_else(|| anyhow::anyhow!("Missing resumed claim"))?;
        ensure!(resumed.id == id && resumed.target == previous.target);
        let stale_accepted = queue.finish(&previous, JobOutcome::Failed)?;
        ensure!(queue.finish(&resumed, JobOutcome::Succeeded)?);
        let proof = serde_json::json!({
            "reopened": reopened,
            "started_automatically": started_automatically,
            "stale_accepted": stale_accepted,
        });
        std::fs::write(output.join("recovery.json"), serde_json::to_vec(&proof)?)?;
        Ok(())
    })
    .await?
}
