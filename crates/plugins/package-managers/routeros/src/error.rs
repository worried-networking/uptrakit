use rootcause::prelude::*;
use thiserror::Error;
use uptrakit_plugin_infrastructure_core::PluginError;
use uptrakit_shared_macros::impl_report_conversion;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RouterOsError {
    #[error("SSH exec failed: {0}")]
    SshExec(String),
    #[error("failed to parse RouterOS output field '{field}' from: {context}")]
    ParseFailure {
        field: &'static str,
        context: String,
    },
    #[error("version not available: {0}")]
    VersionUnavailable(String),
    /// Kept apart from [`Self::SshExec`] so that the plugin error stays
    /// `PluginError::TimedOutUnkillable`, which is not retryable.
    #[error("command timed out and could not be killed")]
    CommandUnkillable,
}

pub type Result<T> = std::result::Result<T, Report<RouterOsError>>;

impl_report_conversion!(
    RouterOsError => PluginError,
    |e: RouterOsError| match e {
        RouterOsError::CommandUnkillable => PluginError::TimedOutUnkillable,
        other => PluginError::PluginInternal(other.to_string()),
    }
);
