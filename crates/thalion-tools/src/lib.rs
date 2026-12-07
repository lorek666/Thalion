//! Built-in tools. Every call goes through the core `PermissionService`.

mod command;
mod files;
mod registry;
mod schema;

pub use command::register_command_tool;
pub use files::{FileCheckpointStore, RecoveryReport, register_file_tools};
pub use registry::{InvocationStatus, ToolDefinition, ToolRegistry};

#[cfg(test)]
mod tests;
