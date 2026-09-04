use crate::error::{CliError, Result};
use crate::store::{load_config, load_credentials};
use rootcause::prelude::*;
use uptrakit_directories::AppDirs;

pub use uptrakit_openapi_client::UptrakitClient;

/// Resolve `server`/`ca_pem` from the store's default profile, if any.
///
/// // SHIM(cli-auth-profiles Plan 2): scalar-equivalent behavior — reads
/// the single `default_profile` entry rather than selecting among named
/// profiles. Full profile selection (`--profile <name>`) lands in Plan 2.
pub(crate) fn default_profile_server_and_ca(
    config: &crate::store::Config,
) -> (Option<String>, Option<String>) {
    match config
        .default_profile
        .as_ref()
        .and_then(|name| config.profiles.get(name))
    {
        Some(profile) => (Some(profile.server.clone()), profile.ca_pem.clone()),
        None => (None, None),
    }
}

/// Resolve `token` from the store's default profile credential, if any.
///
/// // SHIM(cli-auth-profiles Plan 2): see [`default_profile_server_and_ca`].
fn default_profile_token(
    creds: &crate::store::Credentials,
    config: &crate::store::Config,
) -> Option<String> {
    config.default_profile.as_ref().and_then(|name| {
        creds
            .tokens
            .get(name)
            .map(|cred| cred.token.expose_secret().to_string())
    })
}

/// Resolve server URL and API token from overrides or the store's default
/// profile, given an explicit `&AppDirs` handle.
///
/// Priority: explicit override > stored default-profile value. Returns
/// `CliError::NotLoggedIn` if either value is missing.
pub async fn resolve_server_and_token_with(
    dirs: &AppDirs,
    server_override: Option<&str>,
    token_override: Option<&str>,
) -> Result<(String, String)> {
    let config = load_config(dirs).await?;
    let creds = load_credentials(dirs).await?;

    let (stored_server, _stored_ca_pem) = default_profile_server_and_ca(&config);
    let stored_token = default_profile_token(&creds, &config);

    let server = server_override
        .map(|s| s.to_string())
        .or(stored_server)
        .ok_or_else(|| report!(CliError::NotLoggedIn))?;

    let token = token_override
        .map(|t| t.to_string())
        .or(stored_token)
        .ok_or_else(|| report!(CliError::NotLoggedIn))?;

    Ok((server, token))
}

/// Resolve server URL and API token from overrides or stored config/credentials.
///
/// // SHIM(cli-auth-profiles Plan 2): resolves `AppDirs` internally and
/// delegates to [`resolve_server_and_token_with`]; Plan 2 threads a caller-
/// supplied handle through every call site instead.
///
/// Priority: explicit override > stored config/credentials. Returns
/// `CliError::NotLoggedIn` if either value is missing.
pub async fn resolve_server_and_token(
    server_override: Option<&str>,
    token_override: Option<&str>,
) -> Result<(String, String)> {
    let dirs = AppDirs::resolve("cli", None, None).context_to()?;
    resolve_server_and_token_with(&dirs, server_override, token_override).await
}

/// Build an authenticated API client from a store loaded via the given
/// `&AppDirs` handle, or from overrides.
///
/// Loads `ca_pem` from the default profile so that connections to
/// controllers whose TLS certificate was pinned with `uptrakit auth ca
/// trust` succeed. When the connection fails and a custom CA is configured,
/// a recovery hint is attached to the error pointing users toward
/// `uptrakit auth ca trust` / `uptrakit auth ca forget`.
pub async fn authenticated_client_with(
    dirs: &AppDirs,
    server: Option<&str>,
    token: Option<&str>,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<UptrakitClient> {
    let config = load_config(dirs).await?;
    let (_stored_server, ca_pem) = default_profile_server_and_ca(&config);
    let (server, token) = resolve_server_and_token_with(dirs, server, token).await?;

    UptrakitClient::new(
        &server,
        Some(&token),
        insecure,
        ca_pem.as_deref(),
        request_timeout,
    )
    .map_err(|e| {
        if ca_pem.is_some() {
            e.attach(
                "connection failed with a pinned CA; if the controller CA has rotated, run \
                     'uptrakit auth ca trust' to re-establish trust; if the controller now uses \
                     a public CA, run 'uptrakit auth ca forget' to return to system roots",
            )
        } else {
            e
        }
    })
    .context_to()
}

/// Build an authenticated API client from stored config/credentials or overrides.
///
/// // SHIM(cli-auth-profiles Plan 2): resolves `AppDirs` internally and
/// delegates to [`authenticated_client_with`]; Plan 2 threads a caller-
/// supplied handle through every call site instead.
pub async fn authenticated_client(
    server: Option<&str>,
    token: Option<&str>,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<UptrakitClient> {
    let dirs = AppDirs::resolve("cli", None, None).context_to()?;
    authenticated_client_with(&dirs, server, token, insecure, request_timeout).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve AppDirs");
        (config_dir, state_dir, dirs)
    }

    #[tokio::test]
    async fn resolve_server_and_token_with_returns_not_logged_in_when_both_absent() {
        let (_cfg, _state, dirs) = temp_dirs();
        resolve_server_and_token_with(&dirs, None, None)
            .await
            .unwrap_err();
    }

    #[tokio::test]
    async fn resolve_server_and_token_with_uses_default_profile_when_no_override() {
        let (_cfg, _state, dirs) = temp_dirs();
        let name: crate::profile::ProfileName = "prod".parse().expect("valid name");

        let mut config = crate::store::Config::default();
        config.profiles.insert(
            name.clone(),
            crate::store::ProfileConfig::new("https://stored.example.com".into(), None, None),
        );
        config.default_profile = Some(name.clone());
        crate::store::save_config(&dirs, &config)
            .await
            .expect("save config");

        let mut creds = crate::store::Credentials::default();
        creds.tokens.insert(
            name,
            crate::store::ProfileCredential::new(uptrakit_shared_types::SecretString::new(
                "stored-tok",
            )),
        );
        crate::store::save_credentials(&dirs, &creds)
            .await
            .expect("save credentials");

        let (server, token) = resolve_server_and_token_with(&dirs, None, None)
            .await
            .expect("ok");
        assert_eq!(server, "https://stored.example.com");
        assert_eq!(token, "stored-tok");
    }

    #[tokio::test]
    async fn resolve_server_and_token_with_overrides_win_over_default_profile() {
        let (_cfg, _state, dirs) = temp_dirs();
        let name: crate::profile::ProfileName = "prod".parse().expect("valid name");

        let mut config = crate::store::Config::default();
        config.profiles.insert(
            name.clone(),
            crate::store::ProfileConfig::new("https://stored.example.com".into(), None, None),
        );
        config.default_profile = Some(name.clone());
        crate::store::save_config(&dirs, &config)
            .await
            .expect("save config");

        let mut creds = crate::store::Credentials::default();
        creds.tokens.insert(
            name,
            crate::store::ProfileCredential::new(uptrakit_shared_types::SecretString::new(
                "stored-tok",
            )),
        );
        crate::store::save_credentials(&dirs, &creds)
            .await
            .expect("save credentials");

        let (server, token) = resolve_server_and_token_with(
            &dirs,
            Some("https://override.example.com"),
            Some("override-tok"),
        )
        .await
        .expect("ok");
        assert_eq!(server, "https://override.example.com");
        assert_eq!(token, "override-tok");
    }

    /// Reproduces the pre-seam bug: this test previously passed only because
    /// overrides masked whatever the operator's real on-disk config held.
    /// With an explicit temp handle, it now genuinely proves override
    /// precedence in isolation from any real directory.
    #[tokio::test]
    async fn resolve_server_and_token_uses_overrides() {
        let (_cfg, _state, dirs) = temp_dirs();
        let (server, token) =
            resolve_server_and_token_with(&dirs, Some("https://example.com"), Some("tok"))
                .await
                .expect("ok");
        assert_eq!(server, "https://example.com");
        assert_eq!(token, "tok");
    }
}
