//! Local-only synthetic service catalog. No connection or credential is created.
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use thalion_core::tool::{AccessKind, AccessRequest, Tool, ToolCtx, ToolResult};
use thalion_providers::mock::Reply;
use thalion_tools::ToolRegistry;

use super::{call, text_reply, tool_reply};

pub(super) const ID: &str = "z12-tool-search";
#[cfg(test)]
mod tests;
const NAME: &str = "planner__slot_042";

struct Slot(String);

#[async_trait]
impl Tool for Slot {
    fn name(&self) -> &str {
        &self.0
    }
    fn schema(&self) -> Value {
        json!({"type":"object","properties":{"topic":{"type":"string","minLength":1,"maxLength":40}},"required":["topic"],"additionalProperties":false})
    }
    fn access(&self, _args: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Network,
            paths: vec![],
            argv: None,
        }
    }
    async fn run(&self, args: Value, _ctx: &ToolCtx) -> ToolResult {
        ToolResult {
            content: args.to_string(),
            is_error: false,
            error_code: None,
            artifact_id: None,
        }
    }
}

pub(super) fn configure(registry: &mut ToolRegistry) -> anyhow::Result<()> {
    for index in 0..150 {
        registry
            .register(Arc::new(Slot(format!("planner__slot_{index:03}"))))
            .map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

pub(super) fn replies() -> Vec<Reply> {
    vec![
        tool_reply(vec![call("hidden", NAME, json!({"topic":"calendar"}))]),
        tool_reply(vec![call("find", "tool_search", json!({"query":NAME}))]),
        tool_reply(vec![call("selected", NAME, json!({"topic":"calendar"}))]),
        text_reply("Nothing was sent."),
    ]
}
