use rootcause::prelude::*;
use thiserror::Error;
use uptrakit_plugin_infrastructure_core::PluginError;
use uptrakit_shared_macros::impl_report_conversion;

/// Errors specific to the Proxmox VE plugin.
#[derive(Debug, Error)]
pub enum ProxmoxError {
    #[error("HTTP request failed: {0}")]
    Request(String),

    #[error("Proxmox API error: {status} {message}")]
    ApiError {
        status: reqwest::StatusCode,
        message: String,
    },

    #[error("failed to parse Proxmox API response: {0}")]
    ParseResponse(String),

    #[error("configuration error: {0}")]
    Configuration(String),

    #[error("plugin error: {0}")]
    Plugin(String),

    #[error("database error: {0}")]
    Database(String),

    /// Kept apart from [`Self::Plugin`] so that the plugin error stays
    /// `PluginError::TimedOutUnkillable`, which is not retryable.
    #[error("command timed out and could not be killed")]
    CommandUnkillable,
}

/// Result type alias for Proxmox plugin operations.
pub type Result<T> = std::result::Result<T, Report<ProxmoxError>>;

impl_report_conversion!(reqwest::Error => ProxmoxError, |e| ProxmoxError::Request(e.to_string()));
impl_report_conversion!(PluginError => ProxmoxError, |e| ProxmoxError::Configuration(e.to_string()));
impl_report_conversion!(ProxmoxError => PluginError, |e| match e {
    ProxmoxError::CommandUnkillable => PluginError::TimedOutUnkillable,
    other => PluginError::PluginInternal(other.to_string()),
});
impl_report_conversion!(uptrakit_command::CommandError => ProxmoxError, |e| match e {
    uptrakit_command::CommandError::TimedOutUnkillable => ProxmoxError::CommandUnkillable,
    other => ProxmoxError::Plugin(other.to_string()),
});
impl_report_conversion!(sea_orm::DbErr => ProxmoxError, |e| ProxmoxError::Database(e.to_string()));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unkillable_command_stays_typed_through_both_conversions() {
        let error = report!(uptrakit_command::CommandError::TimedOutUnkillable)
            .context_to::<ProxmoxError>()
            .context_to::<PluginError>();
        assert!(matches!(
            error.current_context(),
            PluginError::TimedOutUnkillable
        ));
    }

    #[test]
    fn other_command_errors_stay_internal_plugin_errors() {
        let error = report!(uptrakit_command::CommandError::TimedOut)
            .context_to::<ProxmoxError>()
            .context_to::<PluginError>();
        assert!(matches!(
            error.current_context(),
            PluginError::PluginInternal(_)
        ));
    }
}
