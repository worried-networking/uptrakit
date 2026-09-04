pub mod access;
pub mod certificates;
pub mod nats;
pub mod network;
pub mod oidc;
pub mod provider_github;

pub use access::AccessCommands;
pub use certificates::CertificateCommands;
pub use nats::NatsCommands;
pub use network::NetworkCommands;
pub use oidc::OidcCommands;
pub use provider_github::ProviderGithubCommands;

use crate::client::authenticated_client_with;
use crate::commands::CliContext;
use crate::error::Result;
use crate::output::HumanOutput;
use clap::Subcommand;
use rootcause::prelude::*;
use serde::Serialize;
use uptrakit_openapi_client::types::server_cert::RenewServerCertResponse;
use uptrakit_openapi_client::types::settings_ca::RotateCaResponse;
use uptrakit_openapi_client::types::settings_combined::CombinedSettingsResponse;
use uptrakit_openapi_client::types::settings_reset::{ResetDataRequest, ResetDataResponse};
use uptrakit_openapi_client::types::system_alerts::SystemAlertsResponse;

use self::access::{AccessShowParams, AccessUpdateParams, access_show, access_update};
use self::certificates::{CertificatesUpdateParams, certificates_show, certificates_update};
use self::nats::{nats_clear, nats_set, nats_show};
use self::network::{NetworkUpdateParams, network_show, network_update};
use self::oidc::dispatch_oidc;
use self::provider_github::{
    ProviderGitHubSetParams, provider_github_clear, provider_github_set, provider_github_show,
};

#[derive(Debug, Subcommand)]
pub enum SettingsCommands {
    /// Show combined settings overview
    Show,
    /// Registration and authentication settings
    Access {
        #[command(subcommand)]
        command: AccessCommands,
    },
    /// Agent certificate settings
    Certificates {
        #[command(subcommand)]
        command: CertificateCommands,
    },
    /// Network settings
    Network {
        #[command(subcommand)]
        command: NetworkCommands,
    },
    /// Rotate the CA certificate
    RotateCa,
    /// Renew the server TLS certificate
    RenewServerCert,
    /// OIDC provider management
    Oidc {
        #[command(subcommand)]
        command: OidcCommands,
    },
    /// Show system alerts
    Alerts,
    /// NATS server URL configuration
    Nats {
        #[command(subcommand)]
        command: NatsCommands,
    },
    /// Shared GitHub provider defaults
    ProviderGithub {
        #[command(subcommand)]
        command: ProviderGithubCommands,
    },
    /// Reset all tenant-scoped data (hosts, software items, plugin configs, etc.)
    ResetData {
        /// Confirm the destructive operation (required)
        #[arg(long)]
        confirm: bool,
    },
}

// ── Local types ──────────────────────────────────────────────────────────────

/// Returned by delete operations that have no server response body.
#[derive(Debug, Serialize)]
pub struct DeletedOutput {
    pub message: String,
}

impl HumanOutput for DeletedOutput {
    fn to_human_string(&self) -> String {
        format!("{}\n", self.message)
    }
}

// ── Human output ────────────────────────────────────────────────────────────

impl HumanOutput for CombinedSettingsResponse {
    fn to_human_string(&self) -> String {
        let mut out = String::from("Agent Certificates:\n");
        out.push_str(&format!(
            "  Lifetime (hours):        {}\n",
            self.agent_certificates.lifetime_hours
        ));
        let window_desc = match self.agent_certificates.renewal_window_hours_override {
            None => format!(
                "automatic ({} hours)",
                self.agent_certificates.effective_renewal_window_hours
            ),
            Some(h) => format!("{h} hours (custom override)"),
        };
        out.push_str(&format!("  Renewal Window:          {window_desc}\n"));
        out.push_str("\nEnrollment Tokens:\n");
        out.push_str(&format!(
            "  Active:                  {}\n",
            self.enrollment_tokens.active_count
        ));
        out.push_str(&format!(
            "\nMulti-Tenancy Enabled:     {}\n",
            self.multi_tenancy_enabled
        ));
        out
    }
}

impl HumanOutput for ResetDataResponse {
    fn to_human_string(&self) -> String {
        let d = &self.deleted;
        let mut out = String::from("Data reset completed:\n");
        out.push_str(&format!("  Hosts deleted:          {}\n", d.hosts));
        out.push_str(&format!("  Software items deleted: {}\n", d.software_items));
        out.push_str(&format!("  Plugin configs deleted: {}\n", d.plugin_configs));
        out.push_str(&format!("  Host tags deleted:      {}\n", d.host_tags));
        out.push_str(&format!("  Update history deleted: {}\n", d.update_history));
        out.push_str(&format!("  Update batches deleted: {}\n", d.update_batches));
        out
    }
}

impl HumanOutput for SystemAlertsResponse {
    fn to_human_string(&self) -> String {
        if self.alerts.is_empty() {
            return "No active alerts.\n".to_string();
        }
        let mut out = format!("{:<10} {:<30} MESSAGE\n", "SEVERITY", "TITLE");
        for alert in &self.alerts {
            out.push_str(&format!(
                "{:<10} {:<30} {}\n",
                alert.severity, alert.title, alert.message
            ));
        }
        out
    }
}

// ── Dispatch ─────────────────────────────────────────────────────────────────

pub async fn dispatch(command: SettingsCommands, ctx: &CliContext) -> Result<()> {
    match command {
        SettingsCommands::Show => {
            let resp = show_combined(
                &ctx.dirs,
                ctx.server.as_deref(),
                ctx.token.as_deref(),
                ctx.profile.as_deref(),
                ctx.origins,
                ctx.insecure,
                ctx.request_timeout,
            )
            .await?;
            crate::output::print_output(ctx.format, &resp)?;
        }
        SettingsCommands::Access { command } => match command {
            AccessCommands::Show => {
                let resp = access_show(AccessShowParams {
                    dirs: &ctx.dirs,
                    server: ctx.server.as_deref(),
                    token: ctx.token.as_deref(),
                    profile: ctx.profile.as_deref(),
                    origins: ctx.origins,
                    insecure: ctx.insecure,
                    request_timeout: ctx.request_timeout,
                })
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
            AccessCommands::Update {
                mode,
                token,
                require_token_for_oidc,
                password_auth_enabled,
                two_factor_required,
            } => {
                let resp = access_update(AccessUpdateParams {
                    dirs: &ctx.dirs,
                    server: ctx.server.as_deref(),
                    auth_token: ctx.token.as_deref(),
                    profile: ctx.profile.as_deref(),
                    origins: ctx.origins,
                    insecure: ctx.insecure,
                    request_timeout: ctx.request_timeout,
                    mode,
                    reg_token: token,
                    require_token_for_oidc,
                    password_auth_enabled,
                    two_factor_required,
                })
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
        },
        SettingsCommands::Certificates { command } => match command {
            CertificateCommands::Show => {
                let resp = certificates_show(
                    &ctx.dirs,
                    ctx.server.as_deref(),
                    ctx.token.as_deref(),
                    ctx.profile.as_deref(),
                    ctx.origins,
                    ctx.insecure,
                    ctx.request_timeout,
                )
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
            CertificateCommands::Update {
                lifetime_hours,
                renewal_window_hours,
            } => {
                let resp = certificates_update(CertificatesUpdateParams {
                    lifetime_hours,
                    renewal_window_hours,
                    dirs: &ctx.dirs,
                    server: ctx.server.as_deref(),
                    token: ctx.token.as_deref(),
                    selection: crate::commands::ProfileSelection {
                        profile: ctx.profile.as_deref(),
                        origins: ctx.origins,
                    },
                    insecure: ctx.insecure,
                    request_timeout: ctx.request_timeout,
                })
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
        },
        SettingsCommands::Network { command } => match command {
            NetworkCommands::Show => {
                let resp = network_show(
                    &ctx.dirs,
                    ctx.server.as_deref(),
                    ctx.token.as_deref(),
                    ctx.profile.as_deref(),
                    ctx.origins,
                    ctx.insecure,
                    ctx.request_timeout,
                )
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
            NetworkCommands::Update {
                trusted_proxies,
                real_ip_header,
                sans,
                https_addr,
                fwd_cert_info_header,
                fwd_cert_pem_header,
                pki_addr,
            } => {
                let resp = network_update(NetworkUpdateParams {
                    dirs: &ctx.dirs,
                    server: ctx.server.as_deref(),
                    token: ctx.token.as_deref(),
                    profile: ctx.profile.as_deref(),
                    origins: ctx.origins,
                    insecure: ctx.insecure,
                    trusted_proxies: trusted_proxies
                        .map(|s| s.split(',').map(|v| v.trim().to_string()).collect()),
                    real_ip_header,
                    sans: sans.map(|s| s.split(',').map(|v| v.trim().to_string()).collect()),
                    https_addr,
                    fwd_cert_info_header,
                    fwd_cert_pem_header,
                    pki_addr,
                    request_timeout: ctx.request_timeout,
                })
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
        },
        SettingsCommands::RotateCa => {
            let resp = rotate_ca(
                &ctx.dirs,
                ctx.server.as_deref(),
                ctx.token.as_deref(),
                ctx.profile.as_deref(),
                ctx.origins,
                ctx.insecure,
                ctx.request_timeout,
            )
            .await?;
            crate::output::print_output(ctx.format, &resp)?;
        }
        SettingsCommands::RenewServerCert => {
            let resp = renew_server_cert(
                &ctx.dirs,
                ctx.server.as_deref(),
                ctx.token.as_deref(),
                ctx.profile.as_deref(),
                ctx.origins,
                ctx.insecure,
                ctx.request_timeout,
            )
            .await?;
            crate::output::print_output(ctx.format, &resp)?;
        }
        SettingsCommands::Oidc { command } => dispatch_oidc(command, ctx).await?,
        SettingsCommands::Alerts => {
            let resp = alerts(
                &ctx.dirs,
                ctx.server.as_deref(),
                ctx.token.as_deref(),
                ctx.profile.as_deref(),
                ctx.origins,
                ctx.insecure,
                ctx.request_timeout,
            )
            .await?;
            crate::output::print_output(ctx.format, &resp)?;
        }
        SettingsCommands::Nats { command } => match command {
            NatsCommands::Show => {
                let resp = nats_show(
                    &ctx.dirs,
                    ctx.server.as_deref(),
                    ctx.token.as_deref(),
                    ctx.profile.as_deref(),
                    ctx.origins,
                    ctx.insecure,
                    ctx.request_timeout,
                )
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
            NatsCommands::Set { url } => {
                let resp = nats_set(
                    url,
                    &ctx.dirs,
                    ctx.server.as_deref(),
                    ctx.token.as_deref(),
                    crate::commands::ProfileSelection {
                        profile: ctx.profile.as_deref(),
                        origins: ctx.origins,
                    },
                    ctx.insecure,
                    ctx.request_timeout,
                )
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
                eprintln!(
                    "NATS URL updated. The change will take effect after the controller is restarted."
                );
            }
            NatsCommands::Clear => {
                let resp = nats_clear(
                    &ctx.dirs,
                    ctx.server.as_deref(),
                    ctx.token.as_deref(),
                    ctx.profile.as_deref(),
                    ctx.origins,
                    ctx.insecure,
                    ctx.request_timeout,
                )
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
                eprintln!(
                    "NATS URL cleared. The change will take effect after the controller is restarted."
                );
            }
        },
        SettingsCommands::ProviderGithub { command } => match command {
            ProviderGithubCommands::Show => {
                let resp = provider_github_show(
                    &ctx.dirs,
                    ctx.server.as_deref(),
                    ctx.token.as_deref(),
                    ctx.profile.as_deref(),
                    ctx.origins,
                    ctx.insecure,
                    ctx.request_timeout,
                )
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
            ProviderGithubCommands::Set {
                auth_token,
                api_base_url,
            } => {
                let resp = provider_github_set(ProviderGitHubSetParams {
                    auth_token,
                    api_base_url,
                    dirs: &ctx.dirs,
                    server: ctx.server.as_deref(),
                    token: ctx.token.as_deref(),
                    selection: crate::commands::ProfileSelection {
                        profile: ctx.profile.as_deref(),
                        origins: ctx.origins,
                    },
                    insecure: ctx.insecure,
                    request_timeout: ctx.request_timeout,
                })
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
            ProviderGithubCommands::Clear => {
                let resp = provider_github_clear(
                    &ctx.dirs,
                    ctx.server.as_deref(),
                    ctx.token.as_deref(),
                    ctx.profile.as_deref(),
                    ctx.origins,
                    ctx.insecure,
                    ctx.request_timeout,
                )
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
        },
        SettingsCommands::ResetData { confirm } => {
            if !confirm {
                eprintln!(
                    "Error: You must pass --confirm to reset all data. This action is irreversible."
                );
                std::process::exit(1);
            }
            let resp = reset_data(
                &ctx.dirs,
                ctx.server.as_deref(),
                ctx.token.as_deref(),
                ctx.profile.as_deref(),
                ctx.origins,
                ctx.insecure,
                ctx.request_timeout,
            )
            .await?;
            crate::output::print_output(ctx.format, &resp)?;
        }
    }
    Ok(())
}

// ── Commands ─────────────────────────────────────────────────────────────────

/// Show combined settings overview.
pub async fn show_combined(
    dirs: &uptrakit_directories::AppDirs,
    server: Option<&str>,
    token: Option<&str>,
    profile: Option<&str>,
    origins: crate::commands::GlobalOrigins,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<CombinedSettingsResponse> {
    let client = authenticated_client_with(
        dirs,
        server,
        token,
        profile,
        origins,
        insecure,
        request_timeout,
    )
    .await?;
    client.get_combined_settings().await.context_to()
}

/// Rotate the CA certificate.
pub async fn rotate_ca(
    dirs: &uptrakit_directories::AppDirs,
    server: Option<&str>,
    token: Option<&str>,
    profile: Option<&str>,
    origins: crate::commands::GlobalOrigins,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<RotateCaResponse> {
    let client = authenticated_client_with(
        dirs,
        server,
        token,
        profile,
        origins,
        insecure,
        request_timeout,
    )
    .await?;
    client.rotate_ca().await.context_to()
}

/// Renew the server TLS certificate.
pub async fn renew_server_cert(
    dirs: &uptrakit_directories::AppDirs,
    server: Option<&str>,
    token: Option<&str>,
    profile: Option<&str>,
    origins: crate::commands::GlobalOrigins,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<RenewServerCertResponse> {
    let client = authenticated_client_with(
        dirs,
        server,
        token,
        profile,
        origins,
        insecure,
        request_timeout,
    )
    .await?;
    client.renew_server_certificate().await.context_to()
}

/// Reset all tenant-scoped data.
pub async fn reset_data(
    dirs: &uptrakit_directories::AppDirs,
    server: Option<&str>,
    token: Option<&str>,
    profile: Option<&str>,
    origins: crate::commands::GlobalOrigins,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<ResetDataResponse> {
    let client = authenticated_client_with(
        dirs,
        server,
        token,
        profile,
        origins,
        insecure,
        request_timeout,
    )
    .await?;
    let req = ResetDataRequest {
        confirm: "RESET".to_string(),
    };
    client.reset_data(&req).await.context_to()
}

/// Show system alerts.
pub async fn alerts(
    dirs: &uptrakit_directories::AppDirs,
    server: Option<&str>,
    token: Option<&str>,
    profile: Option<&str>,
    origins: crate::commands::GlobalOrigins,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<SystemAlertsResponse> {
    let client = authenticated_client_with(
        dirs,
        server,
        token,
        profile,
        origins,
        insecure,
        request_timeout,
    )
    .await?;
    client.get_system_alerts().await.context_to()
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use uptrakit_openapi_client::types::enrollment_tokens::EnrollmentTokensSummary;
    use uptrakit_openapi_client::types::settings_agent_certs::AgentCertificateSettingsResponse;
    use uptrakit_openapi_client::types::settings_reset::ResetDeletedCounts;
    use uptrakit_openapi_client::types::system_alerts::{AlertSeverity, SystemAlert};

    #[test]
    fn reset_data_human_output() {
        let resp = ResetDataResponse {
            deleted: ResetDeletedCounts {
                hosts: 5,
                software_items: 10,
                plugin_configs: 3,
                host_tags: 2,
                update_history: 100,
                update_batches: 4,
            },
        };
        let s = resp.to_human_string();
        assert!(s.contains("Data reset completed"), "header missing");
        assert!(s.contains("5"), "hosts count missing");
        assert!(s.contains("10"), "software_items count missing");
        assert!(s.contains("100"), "update_history count missing");
    }

    #[test]
    fn deleted_output_human() {
        let out = DeletedOutput {
            message: "Item abc deleted.".to_string(),
        };
        assert!(out.to_human_string().contains("abc deleted"));
    }

    #[test]
    fn combined_settings_human_output() {
        let resp = CombinedSettingsResponse::new(
            AgentCertificateSettingsResponse {
                lifetime_hours: 8760,
                renewal_window_hours_override: None,
                effective_renewal_window_hours: 336,
            },
            EnrollmentTokensSummary { active_count: 3 },
            false,
        );
        let s = resp.to_human_string();
        assert!(
            s.contains("Agent Certificates"),
            "agent certificates section missing"
        );
        assert!(s.contains("8760"), "lifetime_hours missing");
        assert!(s.contains("3"), "active count missing");
    }

    #[test]
    fn system_alerts_empty() {
        let resp = SystemAlertsResponse { alerts: vec![] };
        assert!(resp.to_human_string().contains("No active alerts"));
    }

    #[test]
    fn system_alerts_has_rows() {
        let resp = SystemAlertsResponse {
            alerts: vec![SystemAlert {
                id: "alert-1".to_string(),
                severity: AlertSeverity::Warning,
                title: "High CPU".to_string(),
                message: "CPU usage above threshold.".to_string(),
                action: None,
            }],
        };
        let s = resp.to_human_string();
        assert!(s.contains("warning"), "severity missing");
        assert!(s.contains("High CPU"), "title missing");
        assert!(s.contains("CPU usage"), "message missing");
    }
}
