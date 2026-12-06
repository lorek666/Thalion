//! Built-in tools. Every call goes through the core `PermissionService`.

mod files;
mod registry;
mod schema;

pub use files::register_file_tools;
pub use registry::{InvocationStatus, ToolDefinition, ToolRegistry};

#[cfg(test)]
mod tests;
