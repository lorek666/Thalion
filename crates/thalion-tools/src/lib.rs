//! Built-in tools. Every call goes through the core `PermissionService`.

mod command;
mod files;
mod http;
mod registry;
mod schema;
mod web;
mod workspace;

pub use command::register_command_tool;
pub use files::project::{ProjectMemory, load_project_memory};
pub use files::{
    CheckpointGcJob, CheckpointRetention, FileCheckpointStore, RecoveryReport, register_file_tools,
    register_organizer_tools,
};
#[cfg(feature = "offline-eval")]
#[doc(hidden)]
pub use http::eval_fixture::{
    EvalReferenceCase, EvalReferenceProbe, register_eval_reference, register_eval_reference_catalog,
};
pub use http::{register_http_request_tool, register_web_read_tool};

pub use registry::{InvocationStatus, ToolDefinition, ToolRegistry};
pub use workspace::{PreparedWorkspaceDiagnostic, SelectedWorkspace};

#[cfg(test)]
mod tests;
