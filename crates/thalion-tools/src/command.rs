use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use thalion_core::tool::{AccessKind, AccessRequest, Tool, ToolCtx, ToolResult};

#[cfg(target_os = "macos")]
use thalion_core::telemetry::redact;

use crate::registry::{ToolRegistry, error_result};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::resolve_program;

pub(crate) const NAME: &str = "run_command";

/// Register the command tool. The application supplies its own executable path
/// and private runtime directory. Cargo installs the fixed launcher alongside it.
pub fn register_command_tool(
    registry: &mut ToolRegistry,
    application: &Path,
    runtime: &Path,
) -> Result<(), String> {
    #[cfg(not(target_os = "macos"))]
    let _ = (application, runtime);
    registry.register(Arc::new(RunCommandTool {
        #[cfg(target_os = "macos")]
        launcher: application.with_file_name("thalion-command-launcher"),
        #[cfg(target_os = "macos")]
        runtime: runtime.to_owned(),
    }))
}

struct RunCommandTool {
    #[cfg(target_os = "macos")]
    launcher: std::path::PathBuf,
    #[cfg(target_os = "macos")]
    runtime: std::path::PathBuf,
}

#[async_trait]
impl Tool for RunCommandTool {
    fn name(&self) -> &str {
        NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "argv": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 256},
                "cwd": {"type": "string", "minLength": 1, "default": "."},
                "timeout_s": {"type": "integer", "minimum": 1, "maximum": 600, "default": 60}
            },
            "required": ["argv"],
            "additionalProperties": false
        })
    }

    fn access(&self, args: &Value) -> AccessRequest {
        AccessRequest {
            kind: AccessKind::Execute,
            paths: vec![args["cwd"].as_str().unwrap_or(".").into()],
            argv: serde_json::from_value(args["argv"].clone()).ok(),
        }
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> ToolResult {
        #[cfg(target_os = "macos")]
        return macos::run(&self.launcher, &self.runtime, args, ctx)
            .await
            .map(|result| ToolResult {
                content: redact(&result.content, &ctx.workspace),
                ..result
            })
            .unwrap_or_else(|(code, message)| error_result(code, message.to_owned()));
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (args, ctx);
            error_result(
                thalion_core::tool::ToolErrorCode::SandboxUnavailable,
                "Seatbelt is unavailable.".to_owned(),
            )
        }
    }
}
