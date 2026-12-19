use rootcause::prelude::*;
use thiserror::Error;

/// Errors that can occur within plugin operations.
#[non_exhaustive]
#[derive(Debug, Error)]
pub enum PluginError {
    #[error("configuration error: {0}")]
    Configuration(String),

    #[error("version parse error: {0}")]
    VersionParse(String),

    #[error("serialization error: {0}")]
    Serialization(String),

    #[error("missing plugin config field: {0}")]
    MissingConfig(String),

    #[error("no release info provided")]
    MissingReleaseInfo,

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

    #[error("install command failed: {0}")]
    InstallFailed(String),

    #[error("plugin internal error: {0}")]
    PluginInternal(String),

    #[error("command killed by signal {0}")]
    KilledBySignal(i32),

    #[error("command timed out and could not be killed")]
    TimedOutUnkillable,
}

impl PluginError {
    /// Whether this error is likely transient and worth retrying.
    ///
    /// Returns `true` for errors caused by subprocess failures, timeouts,
    /// or internal plugin issues that may resolve on a subsequent attempt.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::CommandSpawn(_)
                | Self::CommandFailed(_)
                | Self::CommandWait(_)
                | Self::TimedOut
                | Self::CaptureFailed(_)
                | Self::PluginInternal(_)
                | Self::KilledBySignal(_)
        )
    }
}

/// Result type alias for plugin operations.
pub type Result<T> = std::result::Result<T, Report<PluginError>>;
