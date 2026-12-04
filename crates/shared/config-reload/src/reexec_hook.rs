//! Cross-crate hook for triggering a process reexec when irreversibly-bound
//! config keys change. Defined here so `uptrakit-config-reload` stays ignorant
//! of `controller-runtime`'s reexec internals.

use rootcause::Report;

use crate::config::RuntimeConfig;

/// Hook the coordinator consults for each file-sourced reload cycle.
///
/// The implementation lives in `controller-runtime` and is registered at
/// startup via [`crate::coordinator::ReloadCoordinator::set_reexec_hook`].
/// This keeps the shared `uptrakit-config-reload` crate ignorant of
/// `triage::decide` and `perform_reexec`.
///
/// The coordinator asks [`ReexecHook::reexec_needed`] once per file cycle.
/// That single answer decides both whether the cycle is a no-op and whether
/// [`ReexecHook::trigger_reexec`] is called, so the two cannot disagree.
pub trait ReexecHook: Send + Sync {
    /// Decide whether the change from `prior` to `new` needs a process reexec.
    ///
    /// Pure decision: must not exec. May log.
    fn reexec_needed(&self, prior: &RuntimeConfig, new: &RuntimeConfig) -> bool;

    /// Replace the process image. Called by the coordinator only after
    /// [`ReexecHook::reexec_needed`] returned `true` in the same cycle.
    ///
    /// On a successful `exec()` this diverges and never returns. It returns
    /// the error when `exec()` failed; the process is still running and the
    /// coordinator treats the error as a reload failure.
    ///
    /// **Pre-exec requirement**: flush any async log writers synchronously
    /// before calling `perform_reexec`, because the Tokio runtime is
    /// killed when the process image is replaced. Prefer a synchronous
    /// tracing writer for the controller binary.
    ///
    /// # Errors (returned as the `Report`)
    ///
    /// Wraps the OS error from `exec()` when the binary path is inaccessible
    /// or clearing `FD_CLOEXEC` failed.
    fn trigger_reexec(&self) -> Report;
}
