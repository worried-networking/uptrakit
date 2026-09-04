use crate::client::authenticated_client_with;
use crate::commands::ProfileSelection;
use crate::error::Result;
use crate::output::HumanOutput;
use clap::Subcommand;
use rootcause::prelude::*;
use uptrakit_openapi_client::types::settings_provider_github::{
    GitHubProviderSettingsResponse, UpdateGitHubProviderSettingsRequest,
};

#[derive(Debug, Subcommand)]
pub enum ProviderGithubCommands {
    /// Show the shared GitHub provider defaults
    Show,
    /// Set one or both shared GitHub provider defaults
    Set {
        /// Shared GitHub auth token
        #[arg(long)]
        auth_token: Option<String>,
        /// Shared GitHub API base URL
        #[arg(long)]
        api_base_url: Option<String>,
    },
    /// Clear both shared GitHub provider defaults
    Clear,
}

impl HumanOutput for GitHubProviderSettingsResponse {
    fn to_human_string(&self) -> String {
        let api_base_url = self.api_base_url.as_deref().unwrap_or("-");
        let auth_token = self.auth_token.as_deref().unwrap_or("-");
        format!(
            "API Base URL:   {api_base_url}\nHas Auth Token: {has_auth_token}\nAuth Token:     {auth_token}\n",
            has_auth_token = self.has_auth_token
        )
    }
}

pub async fn provider_github_show(
    dirs: &uptrakit_directories::AppDirs,
    server: Option<&str>,
    token: Option<&str>,
    profile: Option<&str>,
    origins: crate::commands::GlobalOrigins,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<GitHubProviderSettingsResponse> {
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
    client.get_github_provider_settings().await.context_to()
}

/// Parameters for [`provider_github_set`].
pub struct ProviderGitHubSetParams<'a> {
    pub auth_token: Option<String>,
    pub api_base_url: Option<String>,
    pub dirs: &'a uptrakit_directories::AppDirs,
    pub server: Option<&'a str>,
    pub token: Option<&'a str>,
    pub selection: ProfileSelection<'a>,
    pub insecure: bool,
    pub request_timeout: Option<std::time::Duration>,
}

pub async fn provider_github_set(
    params: ProviderGitHubSetParams<'_>,
) -> Result<GitHubProviderSettingsResponse> {
    let client = authenticated_client_with(
        params.dirs,
        params.server,
        params.token,
        params.selection.profile,
        params.selection.origins,
        params.insecure,
        params.request_timeout,
    )
    .await?;
    let req = UpdateGitHubProviderSettingsRequest {
        auth_token: params.auth_token,
        api_base_url: params.api_base_url,
    };
    client
        .update_github_provider_settings(&req)
        .await
        .context_to()
}

pub async fn provider_github_clear(
    dirs: &uptrakit_directories::AppDirs,
    server: Option<&str>,
    token: Option<&str>,
    profile: Option<&str>,
    origins: crate::commands::GlobalOrigins,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<GitHubProviderSettingsResponse> {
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
    let req = UpdateGitHubProviderSettingsRequest {
        auth_token: Some(String::new()),
        api_base_url: Some(String::new()),
    };
    client
        .update_github_provider_settings(&req)
        .await
        .context_to()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_github_settings_human_output_with_values() {
        let resp = GitHubProviderSettingsResponse {
            api_base_url: Some("https://ghe.example.com/api/v3".to_string()),
            has_auth_token: true,
            auth_token: Some("***".to_string()),
        };
        let rendered = resp.to_human_string();
        assert!(rendered.contains("https://ghe.example.com/api/v3"));
        assert!(rendered.contains("true"));
        assert!(rendered.contains("***"));
    }

    #[test]
    fn provider_github_settings_human_output_empty_state() {
        let resp = GitHubProviderSettingsResponse {
            api_base_url: None,
            has_auth_token: false,
            auth_token: None,
        };
        let rendered = resp.to_human_string();
        assert!(rendered.contains('-'));
        assert!(rendered.contains("false"));
    }
}
