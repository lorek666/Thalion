//! Search is a local read through the same dispatcher as the advertised tools.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use thalion_core::agent::ToolDispatcher;
use thalion_core::context::catalog::{Catalog, SEARCH, search_spec};
use thalion_core::tool::{AccessKind, AccessRequest, Tool, ToolCtx, ToolErrorCode, ToolResult};

use super::{Execution, RegisteredTool, ToolRegistry, error_result};

impl ToolRegistry {
    pub(super) fn local_search(&self, name: &str, session: &str) -> Option<RegisteredTool> {
        if name != SEARCH {
            return None;
        }
        let catalog = Catalog::new(self.specs(session));
        catalog.searchable().then(|| RegisteredTool {
            tool: Arc::new(Search(catalog)),
            execution: Execution::Async,
        })
    }
}

struct Search(Catalog);

#[async_trait]
impl Tool for Search {
    fn name(&self) -> &str {
        SEARCH
    }

    fn schema(&self) -> Value {
        search_spec().schema
    }

    fn access(&self, _args: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Read,
            paths: Vec::new(),
            argv: None,
        }
    }

    async fn run(&self, args: Value, _ctx: &ToolCtx) -> ToolResult {
        let Some(query) = args["query"]
            .as_str()
            .map(str::trim)
            .filter(|q| !q.is_empty())
        else {
            return error_result(
                ToolErrorCode::InvalidArguments,
                "A search keyword is required.".into(),
            );
        };
        let selected = self.0.select(Some(query));
        ToolResult {
            content: json!({"tools":selected.matches}).to_string(),
            is_error: false,
            error_code: None,
            artifact_id: None,
        }
    }
}
