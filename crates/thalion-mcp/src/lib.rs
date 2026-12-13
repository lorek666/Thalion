//! MCP discovery and approved calls over host-bound transports.
//!
//! The application owns service selection, authentication and transport setup.
//! A directory response contains display labels and conveys no tool permissions.

mod calls;
mod connected;
mod http;
mod pool;
mod received;
mod restart;
mod stdio;
mod stdio_cache;
mod stdio_pool;

pub use connected::DirectoryBinding;
pub use http::HttpDirectoryBinding;
pub use pool::DirectoryPool;
pub use received::{DirectoryUpdate, ReceivedDirectory};
pub use restart::{ProcessAttempt, ProcessRestart, RestartStatus};
pub use stdio::{StdioLaunch, StdioPipes, StdioProcess};
pub use stdio_pool::{StdioDirectoryPool, StdioDirectoryView};
