#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]
pub mod attachments;
pub mod config;
pub mod mcp;
pub mod memory_store;
pub mod process_group;
pub mod runtime;
pub mod session;
pub mod skills;
pub mod tools;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub mod transaction;
#[cfg(windows)]
mod windows_fs;
