//! Agent loop, context, permissions, memory, jobs and telemetry.
//!
//! This crate must not depend on Tauri.

pub mod agent;

pub mod context;
pub mod diagnostics;
pub mod event;
pub mod jobs;
pub mod memory_extract;
pub mod permission;
pub mod prompt;
pub mod provider;
pub mod session;
pub mod store;
pub mod telemetry;
pub mod tool;
