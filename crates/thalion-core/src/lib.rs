//! Agent loop, context, permissions, memory, jobs and telemetry.
//!
//! This crate must not depend on Tauri.

pub mod event;
pub mod file_io;
pub mod permission;
pub mod provider;
pub mod session;
pub mod tool;
