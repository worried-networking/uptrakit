//! Shared agent logic for Uptrakit agents.
//!
//! This crate provides the shared version-check and update-execution
//! primitives used by both `uptrakit-agent` (local command execution) and
//! `uptrakit-agent-ssh` (remote SSH command execution). The executor is
//! injected by the caller, keeping transport details outside this crate.

pub mod client;
pub mod config_test;
pub mod connection_context;
pub mod error;
pub mod host_info;
mod sudo_grants;
pub mod sudoers;
#[cfg(test)]
mod test_support;
pub mod update;
pub mod version_check;

// ── Public re-exports ────────────────────────────────────────────────────────

pub use client::{
    BG_OP_ABORT_GRACE, BackgroundOps, BgOpKind, InFlightUpdate, UpdateEvent, handle_execute_update,
    handle_graceful_shutdown, run_check_versions, run_discover_software, run_execute_batch_update,
    send_background_result, send_update_output, send_update_result, spawn_background,
    spawn_background_guarded, start_update,
};
pub use connection_context::ConnectionContext;
pub use update::{UpdateExecutionResult, UpdateOutputMessage};
pub use uptrakit_service_sdk::LoopOutcome;
pub use version_check::{VersionCheckOutcome, batch_check_versions, check_version};
