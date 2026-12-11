use std::path::PathBuf;

use serde_json::json;
use thalion_core::provider::{StopReason, StreamEvent, Usage};
use thalion_core::store::{UsageAxis, read_usage_page};
use thalion_providers::mock::Reply;

pub(super) const ID: &str = "z06-usage-dashboard";

pub(super) fn replies() -> Vec<Reply> {
    vec![
        Reply::Stream(vec![
            Ok(StreamEvent::ToolCall(super::call(
                "usage-list",
                "list_dir",
                json!({"path":".","depth":1}),
            ))),
            Ok(StreamEvent::Usage(Usage {
                input: Some(37),
                cached_input: Some(0),
                ..Usage::default()
            })),
            Ok(StreamEvent::Done(StopReason::ToolUse)),
        ]),
        Reply::Stream(vec![
            Ok(StreamEvent::TextDelta("notes.txt".into())),
            Ok(StreamEvent::Usage(Usage {
                output: Some(2),
                ..Usage::default()
            })),
            Ok(StreamEvent::Done(StopReason::EndTurn)),
        ]),
    ]
}

pub(super) async fn capture(runtime: PathBuf, output: PathBuf) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let mut pages = serde_json::Map::new();
        for (key, axis) in [
            ("session", UsageAxis::Session),
            ("task", UsageAxis::Task),
            ("model", UsageAxis::Model),
        ] {
            pages.insert(
                key.to_owned(),
                serde_json::to_value(read_usage_page(&runtime, axis, None)?)?,
            );
        }
        std::fs::write(
            output.join("usage_summary.json"),
            serde_json::to_vec(&pages)?,
        )?;
        Ok(())
    })
    .await?
}
