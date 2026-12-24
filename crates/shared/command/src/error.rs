use rootcause::prelude::*;
use thiserror::Error;

/// Errors that can occur during command execution.
#[non_exhaustive]
#[derive(Debug, Error)]
pub enum CommandError {
    #[error("command spawn failed: {0}")]
    CommandSpawn(#[source] std::io::Error),

    #[error("failed to capture {0}")]
    CaptureFailed(String),

    #[error("command exited with code {0}")]
    CommandFailed(i32),

    #[error("command execution failed: {0}")]
    CommandWait(#[source] std::io::Error),

    #[error("command timed out")]
    TimedOut,

    #[error("unsupported shell variant: {0}")]
    UnsupportedShell(String),

    #[error("unsupported operation: {0}")]
    UnsupportedOperation(String),

    /// PTY allocation failed during interactive command execution.
    #[error("PTY allocation failed: {0}")]
    PtyAllocationFailed(#[source] std::io::Error),

    /// Child terminated by a signal the executor did not send (e.g. OOM-kill,
    /// external SIGTERM). Carries the raw signal number. `0` means "signal
    /// unknown": the local path could not read the number, or the SSH signal
    /// name has no local mapping.
    #[error("command killed by signal {0}")]
    KilledBySignal(i32),

    /// The deadline fired and the process group survived the SIGTERM→SIGKILL
    /// escalation, could not be signalled at all, or was empty while a process
    /// outside it held the output. The command may still be running; callers
    /// must not retry while it might hold resources.
    #[error("command timed out and could not be killed")]
    TimedOutUnkillable,
}

/// Result type alias for command operations.
pub type Result<T> = std::result::Result<T, Report<CommandError>>;
