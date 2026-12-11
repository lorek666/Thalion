//! Read-only MCP directory discovery over a host-bound transport.
//!
//! The application owns service selection, authentication and transport setup.
//! A directory response contains display labels and conveys no tool permissions.

mod connected;
mod pool;
mod received;

pub use connected::DirectoryBinding;
pub use pool::DirectoryPool;
pub use received::{DirectoryUpdate, ReceivedDirectory};
