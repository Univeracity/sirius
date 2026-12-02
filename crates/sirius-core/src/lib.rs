#![deny(clippy::undocumented_unsafe_blocks)]

pub mod adapter;
pub mod artifacts;
pub mod budget;
pub mod check_enrich;
pub mod config;
pub mod diff;
pub mod engine;
pub mod explain;
pub mod external_adapter;
pub(crate) mod manifest;
pub mod policy;
pub mod protocol;
pub mod root;
pub mod session;
#[cfg(unix)]
pub(crate) mod unix_fd;
