use crate::error::{CliError, Result};
use crate::profile::{
    ArgOrigin, GlobalOrigins, ProfileName, ServerUrlSource, capture_server_url,
    parse_profile_selection,
};
use crate::store::{Config, Credentials, ResolvedProfile, load_config, load_credentials};
use rootcause::prelude::*;
use uptrakit_directories::AppDirs;

pub use uptrakit_openapi_client::UptrakitClient;

/// Render an [`ArgOrigin`] as the concrete source text (flag or env var
/// name) for use in error messages that must name the source, never speak
/// generically about "the value".
pub(crate) fn origin_label(origin: ArgOrigin, flag: &str, env: &str) -> String {
    match origin {
        ArgOrigin::Flag => flag.to_string(),
        ArgOrigin::Env => env.to_string(),
        // Absent should never reach these call sites (they only fire when
        // the corresponding value is `Some`), but a label is still needed.
        ArgOrigin::Absent => flag.to_string(),
    }
}

/// The remedy of [`CliError::ProfileServerConflict`] for the source of the
/// server: drop the flag, or `unset` the environment variable.
fn server_conflict_remedy(origin: ArgOrigin) -> String {
    match origin {
        ArgOrigin::Env => "run `unset UPTRAKIT_SERVER`".to_string(),
        ArgOrigin::Flag | ArgOrigin::Absent => "drop --server".to_string(),
    }
}

fn not_logged_in() -> rootcause::Report<CliError> {
    report!(CliError::NotLoggedIn)
}

/// Same as [`not_logged_in`], but names the profile that was consulted and
/// found unusable (pin-only, or dangling) so the operator knows which
/// stored entry to fix instead of guessing.
fn not_logged_in_naming(name: &ProfileName) -> rootcause::Report<CliError> {
    report!(CliError::NotLoggedIn).attach(format!(
        "profile '{name}' has no stored credential (it is pin-only or the credential is \
         missing); run `uptrakit auth login --profile {name}` or select a different profile"
    ))
}

/// Look up a CA pin for `server` across the whole store.
///
/// A profile whose `server` matches but has no `ca_pem` contributes no
/// candidate. Multiple matches that *do* carry a pin must agree, or this
/// aborts naming every disagreeing profile — never silently prefers one.
/// Returns `Ok(None)` when no matching profile carries a pin (callers fall
/// back to system roots).
pub(crate) fn server_scoped_pin(config: &Config, server: &str) -> Result<Option<String>> {
    let mut found: Option<(&ProfileName, &str)> = None;
    let mut disagreeing: Vec<&ProfileName> = Vec::new();

    for (name, profile) in &config.profiles {
        if profile.server != server {
            continue;
        }
        let Some(pin) = profile.ca_pem.as_deref() else {
            continue;
        };
        match found {
            None => found = Some((name, pin)),
            Some((_, existing)) if existing == pin => {}
            Some(_) => disagreeing.push(name),
        }
    }

    if !disagreeing.is_empty() {
        let mut names: Vec<String> = disagreeing.iter().map(|n| n.as_str().to_string()).collect();
        if let Some((first, _)) = found {
            names.push(first.as_str().to_string());
        }
        names.sort();
        names.dedup();
        bail!(CliError::CaPinDisagreement {
            server: server.to_string(),
            names: names.join(", "),
        });
    }

    Ok(found.map(|(_, pin)| pin.to_string()))
}

/// Resolve the effective CA pin for `server`, applying the
/// most-specific-pin-wins carve-out: when the selected/default profile
/// already carries its own pin (`own_pin`), that pin applies directly and
/// no candidate set is built (a disagreeing sibling is not consulted).
/// Otherwise falls back to [`server_scoped_pin`].
pub(crate) fn ca_pem_for_server(
    config: &Config,
    server: &str,
    own_pin: Option<&str>,
) -> Result<Option<String>> {
    match own_pin {
        Some(pin) => Ok(Some(pin.to_string())),
        None => server_scoped_pin(config, server),
    }
}

/// Collect the CA-pin candidate for a login against `server`, applying the
/// most-specific-pin carve-out: when `login_target` already carries its own
/// pin, that pin applies directly and no sibling candidate set is consulted.
///
/// This is the single definition of the candidate-collection rule. The
/// pre-grant collection and the in-lock write recheck both call it, so the two
/// sites cannot diverge on the carve-out. A divergence there would orphan a
/// freshly minted token on every login to a server that has a disagreeing
/// sibling.
pub(crate) fn candidate_pin_for_login(
    config: &Config,
    login_target: Option<&ProfileName>,
    server: &str,
) -> Result<Option<String>> {
    let own_pin = login_target
        .and_then(|n| config.profiles.get(n))
        .and_then(|p| p.ca_pem.as_deref());
    ca_pem_for_server(config, server, own_pin)
}

/// Case 2: `--token` (raw) resolved. Resolves `(server, ca_pem)`; the token
/// itself is the raw override, handled by the caller.
fn resolve_case_token_override(
    config: &Config,
    server_override: Option<&str>,
    origins: GlobalOrigins,
) -> Result<(String, Option<String>)> {
    if let Some(raw) = server_override {
        let source = match origins.server {
            ArgOrigin::Env => ServerUrlSource::Env,
            _ => ServerUrlSource::Flag,
        };
        let normalized = capture_server_url(raw, source).context_to()?;
        let pin = server_scoped_pin(config, &normalized)?;
        return Ok((normalized, pin));
    }

    let Some(default_name) = &config.default_profile else {
        return Err(not_logged_in());
    };
    let Some(profile) = config.profiles.get(default_name) else {
        return Err(not_logged_in());
    };
    if profile.email.is_none() {
        // A pin-only default is not borrowed as the server source.
        return Err(not_logged_in_naming(default_name));
    }

    let ca_pem = ca_pem_for_server(config, &profile.server, profile.ca_pem.as_deref())?;
    Ok((profile.server.clone(), ca_pem))
}

/// Case 3: `--profile <name>` resolved.
fn resolve_case_named_profile(
    config: &Config,
    creds: &Credentials,
    name: &ProfileName,
    server_override: Option<&str>,
    origins: GlobalOrigins,
) -> Result<(String, String, Option<String>)> {
    // Precedes the --server conflict check: a mistyped --profile reports
    // "unknown profile", not "conflict".
    if !config.profiles.contains_key(name) {
        return Err(crate::store::unknown_profile_error(config, name));
    }

    if server_override.is_some() {
        bail!(CliError::ProfileServerConflict {
            server_source: origin_label(origins.server, "--server", "UPTRAKIT_SERVER"),
            profile_source: origin_label(origins.profile, "--profile", "UPTRAKIT_PROFILE"),
            remedy: server_conflict_remedy(origins.server),
        });
    }

    match crate::store::resolve_profile(config, creds, name) {
        ResolvedProfile::LoggedIn {
            config: profile,
            credential,
        } => {
            let ca_pem = ca_pem_for_server(config, &profile.server, profile.ca_pem.as_deref())?;
            Ok((
                profile.server,
                credential.token.expose_secret().to_string(),
                ca_pem,
            ))
        }
        ResolvedProfile::NotLoggedIn { name } => Err(not_logged_in_naming(&name)),
    }
}

/// Case 4: neither `--token` nor `--profile` resolved — use the default
/// profile for both server and token.
fn resolve_case_default(
    config: &Config,
    creds: &Credentials,
    server_override: Option<&str>,
    origins: GlobalOrigins,
) -> Result<(String, String, Option<String>)> {
    let Some(default_name) = &config.default_profile else {
        return Err(not_logged_in());
    };

    if server_override.is_some() {
        bail!(CliError::ProfileServerConflict {
            server_source: origin_label(origins.server, "--server", "UPTRAKIT_SERVER"),
            profile_source: format!("default profile '{default_name}'"),
            remedy: server_conflict_remedy(origins.server),
        });
    }

    match crate::store::resolve_profile(config, creds, default_name) {
        ResolvedProfile::LoggedIn {
            config: profile,
            credential,
        } => {
            let ca_pem = ca_pem_for_server(config, &profile.server, profile.ca_pem.as_deref())?;
            Ok((
                profile.server,
                credential.token.expose_secret().to_string(),
                ca_pem,
            ))
        }
        ResolvedProfile::NotLoggedIn { name } => Err(not_logged_in_naming(&name)),
    }
}

/// Resolve server URL, API token, and effective CA pin for an invocation,
/// given an explicit `&AppDirs` handle plus the raw `--server`/`--token`/
/// `--profile` overrides and their [`GlobalOrigins`] provenance.
///
/// Implements a four-case resolution:
///
/// 1. `--token` and `--profile` both resolved → [`CliError::TokenProfileConflict`].
/// 2. `--token` resolved → server from `--server` else the default profile
///    (a pin-only default is not borrowed); CA pin follows the server.
/// 3. `--profile <name>` resolved → that profile supplies server/token/pin;
///    `--server` alongside is rejected ([`CliError::ProfileServerConflict`]).
/// 4. Neither resolved → the default profile supplies server/token/pin;
///    `--server` alongside is rejected the same way.
pub async fn resolve_server_and_token_with(
    dirs: &AppDirs,
    server_override: Option<&str>,
    token_override: Option<&str>,
    profile_selection: Option<&str>,
    origins: GlobalOrigins,
) -> Result<(String, String, Option<String>)> {
    let profile = parse_profile_selection(profile_selection, origins.profile).context_to()?;

    if token_override.is_some() && profile.is_some() {
        bail!(CliError::TokenProfileConflict {
            token_source: origin_label(origins.token, "--token", "UPTRAKIT_TOKEN"),
            profile_source: origin_label(origins.profile, "--profile", "UPTRAKIT_PROFILE"),
        });
    }

    let config = load_config(dirs).await?;
    let creds = load_credentials(dirs).await?;

    if let Some(token) = token_override {
        let (server, ca_pem) = resolve_case_token_override(&config, server_override, origins)?;
        return Ok((server, token.to_string(), ca_pem));
    }

    if let Some(name) = &profile {
        return resolve_case_named_profile(&config, &creds, name, server_override, origins);
    }

    resolve_case_default(&config, &creds, server_override, origins)
}

/// Build an authenticated API client from a store loaded via the given
/// `&AppDirs` handle, or from overrides, returning the effective CA pin
/// alongside the client so callers that also need it (e.g. `auth status`)
/// don't re-read the store.
///
/// When the connection fails and a custom CA is configured, a recovery hint
/// is attached to the error pointing users toward `uptrakit auth ca trust` /
/// `uptrakit auth ca forget`.
pub async fn authenticated_client_with_pin(
    dirs: &AppDirs,
    server: Option<&str>,
    token: Option<&str>,
    profile: Option<&str>,
    origins: GlobalOrigins,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<(UptrakitClient, Option<String>)> {
    let (server, token, ca_pem) =
        resolve_server_and_token_with(dirs, server, token, profile, origins).await?;

    let client = UptrakitClient::new(
        &server,
        Some(&token),
        insecure,
        ca_pem.as_deref(),
        request_timeout,
    )
    .map_err(|e| {
        if ca_pem.is_some() {
            e.attach(format!(
                "connection failed with a pinned CA; if the Controller CA has rotated, run \
                 'uptrakit auth ca trust --server {server}' to re-establish trust; if the \
                 Controller now uses a public CA, run 'uptrakit auth ca forget --server {server}' \
                 to return to system roots"
            ))
        } else {
            e
        }
    })
    .context_to()?;

    Ok((client, ca_pem))
}

/// Build an authenticated API client from stored config/credentials or
/// overrides. Thin wrapper over [`authenticated_client_with_pin`] that
/// drops the resolved pin, for the many call sites that only need a client.
pub async fn authenticated_client_with(
    dirs: &AppDirs,
    server: Option<&str>,
    token: Option<&str>,
    profile: Option<&str>,
    origins: GlobalOrigins,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<UptrakitClient> {
    let (client, _pin) = authenticated_client_with_pin(
        dirs,
        server,
        token,
        profile,
        origins,
        insecure,
        request_timeout,
    )
    .await?;
    Ok(client)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_origins() -> GlobalOrigins {
        GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Absent,
        }
    }

    fn temp_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve AppDirs");
        (config_dir, state_dir, dirs)
    }

    async fn seed_logged_in_default(dirs: &AppDirs, name: &str, server: &str, token: &str) {
        let profile_name: crate::profile::ProfileName = name.parse().expect("valid name");
        let mut config = crate::store::Config::default();
        config.profiles.insert(
            profile_name.clone(),
            crate::store::ProfileConfig::new(
                server.to_string(),
                Some(format!("{name}@example.com")),
                None,
            ),
        );
        config.default_profile = Some(profile_name.clone());
        crate::store::save_config(dirs, &config)
            .await
            .expect("save config");

        let mut creds = crate::store::Credentials::default();
        creds.tokens.insert(
            profile_name,
            crate::store::ProfileCredential::new(uptrakit_shared_types::SecretString::new(token)),
        );
        crate::store::save_credentials(dirs, &creds)
            .await
            .expect("save credentials");
    }

    #[tokio::test]
    async fn returns_not_logged_in_when_both_absent() {
        let (_cfg, _state, dirs) = temp_dirs();
        resolve_server_and_token_with(&dirs, None, None, None, no_origins())
            .await
            .unwrap_err();
    }

    #[tokio::test]
    async fn case4_uses_default_profile_when_no_override() {
        let (_cfg, _state, dirs) = temp_dirs();
        seed_logged_in_default(&dirs, "prod", "https://stored.example.com", "stored-tok").await;

        let (server, token, _pin) =
            resolve_server_and_token_with(&dirs, None, None, None, no_origins())
                .await
                .expect("ok");
        assert_eq!(server, "https://stored.example.com");
        assert_eq!(token, "stored-tok");
    }

    #[tokio::test]
    async fn case2_token_override_wins_with_explicit_server() {
        let (_cfg, _state, dirs) = temp_dirs();
        seed_logged_in_default(&dirs, "prod", "https://stored.example.com", "stored-tok").await;

        let origins = GlobalOrigins {
            server: ArgOrigin::Flag,
            token: ArgOrigin::Flag,
            profile: ArgOrigin::Absent,
        };
        let (server, token, _pin) = resolve_server_and_token_with(
            &dirs,
            Some("https://override.example.com"),
            Some("override-tok"),
            None,
            origins,
        )
        .await
        .expect("ok");
        assert_eq!(server, "https://override.example.com");
        assert_eq!(token, "override-tok");
    }

    #[tokio::test]
    async fn case2_invalid_server_names_its_concrete_source() {
        use crate::profile::{InvalidServerUrl, ServerUrlSource};
        let (_cfg, _state, dirs) = temp_dirs();
        for (origin, expected) in [
            (ArgOrigin::Env, ServerUrlSource::Env),
            (ArgOrigin::Flag, ServerUrlSource::Flag),
        ] {
            let origins = GlobalOrigins {
                server: origin,
                token: ArgOrigin::Flag,
                profile: ArgOrigin::Absent,
            };
            let err = resolve_server_and_token_with(
                &dirs,
                Some("ftp://ctrl.example.com"),
                Some("tok"),
                None,
                origins,
            )
            .await
            .expect_err("ftp must fail the gate");
            match err.current_context() {
                CliError::InvalidServerUrl(InvalidServerUrl::InvalidScheme { origin, .. }) => {
                    assert_eq!(*origin, expected);
                }
                other => panic!("expected InvalidScheme, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn case2_token_only_uses_default_profile_server() {
        let (_cfg, _state, dirs) = temp_dirs();
        seed_logged_in_default(&dirs, "prod", "https://stored.example.com", "stored-tok").await;

        let origins = GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Flag,
            profile: ArgOrigin::Absent,
        };
        let (server, token, _pin) =
            resolve_server_and_token_with(&dirs, None, Some("override-tok"), None, origins)
                .await
                .expect("ok");
        assert_eq!(server, "https://stored.example.com");
        assert_eq!(token, "override-tok");
    }

    #[tokio::test]
    async fn case1_token_and_profile_conflict_names_sources() {
        let (_cfg, _state, dirs) = temp_dirs();
        let origins = GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Flag,
            profile: ArgOrigin::Env,
        };
        let err = resolve_server_and_token_with(&dirs, None, Some("tok"), Some("prod"), origins)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("--token"), "missing --token in: {msg}");
        assert!(
            msg.contains("UPTRAKIT_PROFILE"),
            "missing env name in: {msg}"
        );
    }

    #[tokio::test]
    async fn case3_unknown_profile_lists_stored_names() {
        let (_cfg, _state, dirs) = temp_dirs();
        seed_logged_in_default(&dirs, "prod", "https://stored.example.com", "stored-tok").await;

        let origins = GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Flag,
        };
        let err = resolve_server_and_token_with(&dirs, None, None, Some("nope"), origins)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("nope"), "missing name in: {msg}");
        assert!(msg.contains("prod"), "missing stored name in: {msg}");
    }

    #[tokio::test]
    async fn case3_selection_leaves_the_stored_default_unchanged() {
        let (_cfg, _state, dirs) = temp_dirs();
        seed_logged_in_default(&dirs, "other", "https://other.example.com", "other-tok").await;
        let mut config = crate::store::load_config(&dirs).await.expect("load");
        let prod: crate::profile::ProfileName = "prod".parse().expect("valid name");
        config.profiles.insert(
            prod.clone(),
            crate::store::ProfileConfig::new(
                "https://prod.example.com".into(),
                Some("prod@example.com".into()),
                None,
            ),
        );
        config.default_profile = Some(prod.clone());
        crate::store::save_config(&dirs, &config)
            .await
            .expect("save config");

        let origins = GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Flag,
        };
        let (server, token, _pin) =
            resolve_server_and_token_with(&dirs, None, None, Some("other"), origins)
                .await
                .expect("ok");
        assert_eq!(server, "https://other.example.com");
        assert_eq!(token, "other-tok");

        let after = crate::store::load_config(&dirs).await.expect("reload");
        assert_eq!(after.default_profile, Some(prod));
    }

    #[tokio::test]
    async fn case3_server_alongside_profile_is_rejected() {
        let (_cfg, _state, dirs) = temp_dirs();
        seed_logged_in_default(&dirs, "prod", "https://stored.example.com", "stored-tok").await;

        let origins = GlobalOrigins {
            server: ArgOrigin::Flag,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Flag,
        };
        let err = resolve_server_and_token_with(
            &dirs,
            Some("https://elsewhere.example.com"),
            None,
            Some("prod"),
            origins,
        )
        .await
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("--server"), "missing --server in: {msg}");
        assert!(msg.contains("--profile"), "missing --profile in: {msg}");
        assert!(
            msg.contains("drop --server"),
            "missing the flag remedy in: {msg}"
        );
        assert!(
            msg.contains("raw --token"),
            "missing the token remedy in: {msg}"
        );
        assert!(!msg.contains("unset"), "the flag has no env remedy: {msg}");
    }

    #[tokio::test]
    async fn case4_server_alongside_default_is_rejected() {
        let (_cfg, _state, dirs) = temp_dirs();
        seed_logged_in_default(&dirs, "prod", "https://stored.example.com", "stored-tok").await;

        let origins = GlobalOrigins {
            server: ArgOrigin::Env,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Absent,
        };
        let err = resolve_server_and_token_with(
            &dirs,
            Some("https://elsewhere.example.com"),
            None,
            None,
            origins,
        )
        .await
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("UPTRAKIT_SERVER"),
            "missing env name in: {msg}"
        );
        assert!(
            msg.contains("prod"),
            "missing default profile name in: {msg}"
        );
        // No --profile was given, so the remedy must not ask to omit one.
        assert!(
            msg.contains("unset UPTRAKIT_SERVER"),
            "missing the env remedy in: {msg}"
        );
        assert!(
            msg.contains("raw --token"),
            "missing the token remedy in: {msg}"
        );
        assert!(
            !msg.contains("omit --profile"),
            "remedy for an absent flag: {msg}"
        );
        assert!(
            !msg.contains("drop --server"),
            "the env has no flag remedy: {msg}"
        );
    }

    /// The hint must name the failing profile's own server: a bare
    /// `auth ca trust` would act on the default profile's server instead.
    #[tokio::test(start_paused = true)]
    async fn pinned_connection_failure_hint_names_the_resolved_server() {
        let (_c, _s, dirs) = temp_dirs();
        seed_logged_in_default(&dirs, "other", "https://b.example.com", "tok").await;
        let mut config = crate::store::load_config(&dirs).await.expect("load");
        for profile in config.profiles.values_mut() {
            profile.ca_pem =
                Some("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".into());
        }
        crate::store::save_config(&dirs, &config)
            .await
            .expect("save config");

        let err = authenticated_client_with_pin(&dirs, None, None, None, no_origins(), false, None)
            .await
            .err()
            .expect("a broken pin must fail the client build");
        let dbg = format!("{err:?}");
        for command in [
            "'uptrakit auth ca trust --server https://b.example.com'",
            "'uptrakit auth ca forget --server https://b.example.com'",
        ] {
            assert!(dbg.contains(command), "missing {command}: {dbg}");
        }
    }

    #[tokio::test]
    async fn case3_pin_only_selected_profile_is_not_logged_in() {
        let (_cfg, _state, dirs) = temp_dirs();
        let name: crate::profile::ProfileName = "pinonly".parse().expect("valid name");
        let mut config = crate::store::Config::default();
        config.profiles.insert(
            name.clone(),
            crate::store::ProfileConfig::new(
                "https://pinned.example.com".into(),
                None,
                Some("pem-data".into()),
            ),
        );
        crate::store::save_config(&dirs, &config)
            .await
            .expect("save config");

        let origins = GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Flag,
        };
        let err = resolve_server_and_token_with(&dirs, None, None, Some("pinonly"), origins)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("pinonly"));
    }

    #[tokio::test]
    async fn case2_default_pin_only_is_not_borrowed() {
        let (_cfg, _state, dirs) = temp_dirs();
        let name: crate::profile::ProfileName = "pinonly".parse().expect("valid name");
        let mut config = crate::store::Config::default();
        config.profiles.insert(
            name.clone(),
            crate::store::ProfileConfig::new(
                "https://pinned.example.com".into(),
                None,
                Some("pem-data".into()),
            ),
        );
        config.default_profile = Some(name.clone());
        crate::store::save_config(&dirs, &config)
            .await
            .expect("save config");

        let origins = GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Flag,
            profile: ArgOrigin::Absent,
        };
        let err = resolve_server_and_token_with(&dirs, None, Some("tok"), None, origins)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("pinonly"));
    }

    #[tokio::test]
    async fn explicit_server_normalizes_before_pin_lookup() {
        let (_cfg, _state, dirs) = temp_dirs();
        let name: crate::profile::ProfileName = "prod".parse().expect("valid name");
        let mut config = crate::store::Config::default();
        config.profiles.insert(
            name.clone(),
            crate::store::ProfileConfig::new(
                "https://example.com".into(),
                Some("prod@example.com".into()),
                Some("pem-data".into()),
            ),
        );
        crate::store::save_config(&dirs, &config)
            .await
            .expect("save config");

        let origins = GlobalOrigins {
            server: ArgOrigin::Flag,
            token: ArgOrigin::Flag,
            profile: ArgOrigin::Absent,
        };
        // Trailing-slash + explicit default port should still match the
        // normalized stored key.
        let (server, _token, pin) = resolve_server_and_token_with(
            &dirs,
            Some("https://example.com:443/"),
            Some("tok"),
            None,
            origins,
        )
        .await
        .expect("ok");
        assert_eq!(server, "https://example.com");
        assert_eq!(pin.as_deref(), Some("pem-data"));
    }

    #[tokio::test]
    async fn explicit_server_no_match_uses_system_roots() {
        let (_cfg, _state, dirs) = temp_dirs();
        let origins = GlobalOrigins {
            server: ArgOrigin::Flag,
            token: ArgOrigin::Flag,
            profile: ArgOrigin::Absent,
        };
        let (server, _token, pin) = resolve_server_and_token_with(
            &dirs,
            Some("https://unknown.example.com"),
            Some("tok"),
            None,
            origins,
        )
        .await
        .expect("ok");
        assert_eq!(server, "https://unknown.example.com");
        assert_eq!(pin, None);
    }

    #[tokio::test]
    async fn disagreeing_pins_for_same_server_abort() {
        let (_cfg, _state, dirs) = temp_dirs();
        let a: crate::profile::ProfileName = "a".parse().expect("valid name");
        let b: crate::profile::ProfileName = "b".parse().expect("valid name");
        let mut config = crate::store::Config::default();
        config.profiles.insert(
            a,
            crate::store::ProfileConfig::new(
                "https://shared.example.com".into(),
                Some("a@example.com".into()),
                Some("pem-a".into()),
            ),
        );
        config.profiles.insert(
            b,
            crate::store::ProfileConfig::new(
                "https://shared.example.com".into(),
                Some("b@example.com".into()),
                Some("pem-b".into()),
            ),
        );
        crate::store::save_config(&dirs, &config)
            .await
            .expect("save config");

        let origins = GlobalOrigins {
            server: ArgOrigin::Flag,
            token: ArgOrigin::Flag,
            profile: ArgOrigin::Absent,
        };
        let err = resolve_server_and_token_with(
            &dirs,
            Some("https://shared.example.com"),
            Some("tok"),
            None,
            origins,
        )
        .await
        .unwrap_err();
        let CliError::CaPinDisagreement { server, names } = err.current_context() else {
            panic!("expected CaPinDisagreement: {err:?}");
        };
        assert_eq!(server, "https://shared.example.com");
        assert_eq!(names, "a, b");
        // The remedy must name the server whose pins disagree.
        let msg = err.to_string();
        assert!(
            msg.contains("`uptrakit auth ca trust --server https://shared.example.com`"),
            "{msg}"
        );
    }

    #[tokio::test]
    async fn unpinned_match_contributes_no_candidate() {
        let (_cfg, _state, dirs) = temp_dirs();
        let a: crate::profile::ProfileName = "a".parse().expect("valid name");
        let mut config = crate::store::Config::default();
        config.profiles.insert(
            a,
            crate::store::ProfileConfig::new(
                "https://shared.example.com".into(),
                Some("a@example.com".into()),
                None,
            ),
        );
        crate::store::save_config(&dirs, &config)
            .await
            .expect("save config");

        let origins = GlobalOrigins {
            server: ArgOrigin::Flag,
            token: ArgOrigin::Flag,
            profile: ArgOrigin::Absent,
        };
        let (_server, _token, pin) = resolve_server_and_token_with(
            &dirs,
            Some("https://shared.example.com"),
            Some("tok"),
            None,
            origins,
        )
        .await
        .expect("ok");
        assert_eq!(pin, None);
    }

    #[tokio::test]
    async fn carve_out_pinned_default_ignores_disagreeing_sibling() {
        let (_cfg, _state, dirs) = temp_dirs();
        let default_name: crate::profile::ProfileName = "prod".parse().expect("valid name");
        let sibling: crate::profile::ProfileName = "sibling".parse().expect("valid name");
        let mut config = crate::store::Config::default();
        config.profiles.insert(
            default_name.clone(),
            crate::store::ProfileConfig::new(
                "https://shared.example.com".into(),
                Some("prod@example.com".into()),
                Some("pem-own".into()),
            ),
        );
        config.profiles.insert(
            sibling,
            crate::store::ProfileConfig::new(
                "https://shared.example.com".into(),
                Some("sibling@example.com".into()),
                Some("pem-other".into()),
            ),
        );
        config.default_profile = Some(default_name.clone());
        crate::store::save_config(&dirs, &config)
            .await
            .expect("save config");

        let mut creds = crate::store::Credentials::default();
        creds.tokens.insert(
            default_name,
            crate::store::ProfileCredential::new(uptrakit_shared_types::SecretString::new(
                "prod-tok",
            )),
        );
        crate::store::save_credentials(&dirs, &creds)
            .await
            .expect("save credentials");

        // No conflict — the pinned default's own pin wins without
        // consulting the disagreeing sibling.
        let (_server, _token, pin) =
            resolve_server_and_token_with(&dirs, None, None, None, no_origins())
                .await
                .expect("ok — most-specific-pin carve-out applies");
        assert_eq!(pin.as_deref(), Some("pem-own"));
    }

    /// A default that names no entry must never select another profile: that
    /// would send the token of an account that the Operator did not choose.
    #[tokio::test]
    async fn case4_dangling_default_never_selects_another_profile() {
        let (_cfg, _state, dirs) = temp_dirs();
        let other: crate::profile::ProfileName = "other".parse().expect("valid name");
        let mut config = crate::store::Config::default();
        config.profiles.insert(
            other.clone(),
            crate::store::ProfileConfig::new(
                "https://other.example.com".into(),
                Some("other@example.com".into()),
                None,
            ),
        );
        config.default_profile = Some("ghost".parse().expect("valid name"));
        crate::store::save_config(&dirs, &config)
            .await
            .expect("save config");
        let mut creds = crate::store::Credentials::default();
        creds.tokens.insert(
            other,
            crate::store::ProfileCredential::new(uptrakit_shared_types::SecretString::new(
                "other-tok",
            )),
        );
        crate::store::save_credentials(&dirs, &creds)
            .await
            .expect("save credentials");

        let err = resolve_server_and_token_with(&dirs, None, None, None, no_origins())
            .await
            .expect_err("the default names no entry");
        assert!(
            matches!(err.current_context(), CliError::NotLoggedIn),
            "{err:?}"
        );
        assert!(format!("{err:?}").contains("profile 'ghost'"), "{err:?}");
    }
}
