// TODO: cover slow_down / access_denied / verification_uri_complete flows via mock server once the harness lands
use crate::client::{UptrakitClient, authenticated_client_with, authenticated_client_with_pin};
use crate::commands::{CliContext, ProfileSelection};
use crate::error::{CliError, Result};
use crate::output::HumanOutput;
use crate::profile::{
    ArgOrigin, GlobalOrigins, ProfileName, ServerUrlSource, capture_server_url,
    derive_default_profile_name, parse_profile_selection,
};
use crate::store::{
    Config, ProfileConfig, ProfileCredential, ProfileRowState, TrustOutcome, WriteOrder,
    classify_rows, load_config, with_locked_store,
};
// The test modules below reach these through `use super::*`.
#[cfg(test)]
use crate::profile::derive_host_form_name;
#[cfg(test)]
use crate::store::{Credentials, load_credentials, save_config};
use clap::Subcommand;
use rootcause::prelude::*;
use serde::Serialize;
#[cfg(test)]
use std::collections::BTreeSet;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uptrakit_directories::AppDirs;
use uptrakit_openapi_client::ClientError;
use uptrakit_openapi_client::Uuid;
use uptrakit_openapi_client::types::api_tokens::CreateApiTokenRequest;
use uptrakit_openapi_client::types::auth::AuthorityStatus;
use uptrakit_openapi_client::types::oauth::{
    DeviceAuthorizationRequest, DeviceAuthorizationResponse, OAuthErrorCode, OAuthTokenRequest,
};
use uptrakit_shared_types::{MaskedEmail, SecretString};

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use sha2::{Digest, Sha256};

const CLI_CLIENT_ID: &str = "uptrakit-cli";
const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// Parse a `--tofu=<value>` fingerprint string into normalized 64-char lowercase hex.
///
/// Accepts plain 64-char lowercase hex or a `sha256:` prefix.
///
/// # Errors
///
/// Returns an error if the algorithm prefix is not `sha256`, the hex part is
/// not exactly 64 characters, or it contains non-lowercase-hex characters.
pub fn parse_fingerprint(s: &str) -> Result<String> {
    let hex_part = if let Some(rest) = s.strip_prefix("sha256:") {
        rest
    } else if let Some((prefix, _rest)) = s.split_once(':') {
        bail!(CliError::Other(format!(
            "unsupported fingerprint algorithm '{prefix}'; supported: sha256"
        )));
    } else {
        s
    };

    if hex_part.len() != 64 || !hex_part.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
        bail!(CliError::Other(
            "invalid fingerprint: expected 64 lowercase hex characters".into()
        ));
    }

    Ok(hex_part.to_string())
}

/// Decode a PEM-encoded certificate and return its SHA-256 fingerprint as 64-char lowercase hex.
fn pem_fingerprint(pem: &str) -> Result<String> {
    let der = CertificateDer::from_pem_slice(pem.as_bytes()).map_err(|e| {
        report!(CliError::Other(format!(
            "failed to parse CA certificate PEM: {e:?}"
        )))
    })?;
    let mut h = Sha256::new();
    h.update(der.as_ref());
    Ok(uptrakit_shared_types::hex::encode(h.finalize()))
}

/// Fetch the controller CA over an intentionally-insecure bootstrap client
/// and return `(pem, sha256_fingerprint)`.
///
/// SsrfSafeResolver intentionally omitted: CLI tool where operator IS the
/// user — they either typed the server URL directly or explicitly
/// confirmed a LAN-discovered one before any request is sent. Restricting
/// private-range IPs breaks legitimate self-hosted setups. The workspace
/// SSRF rule targets server-side paths processing user-submitted URLs;
/// the documented operator-context exception lives in
/// docs/security/secure-development.md (SSRF section).
async fn fetch_ca(server: &str) -> Result<(String, String)> {
    #[expect(
        clippy::disallowed_methods,
        reason = "internal-only/operator-context client per docs/security/secure-development.md (SSRF section): connects to the operator's own controller; explicit limited(10) redirect policy set"
    )]
    let bootstrap_client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(60))
        .tls_danger_accept_invalid_certs(true)
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .context_to()?;

    let ca_url = format!("{}/api/v1/pki/ca.crt", server.trim_end_matches('/'));
    let fetched_pem = bootstrap_client
        .get(&ca_url)
        .send()
        .await
        .context_to()?
        .error_for_status()
        .context_to()?
        .text()
        .await
        .context_to()?;

    let fetched_fp = pem_fingerprint(&fetched_pem)?;
    Ok((fetched_pem, fetched_fp))
}

/// Fetch the controller CA, optionally verify its fingerprint, and prompt
/// for interactive confirmation. Returns the accepted PEM — the caller owns
/// persisting it (and printing the "trusted and stored" line) at its own
/// write site, so nothing is written or announced when this returns `Err`.
///
/// Used by both `auth login --tofu` and `auth ca trust`. `stored_pin` is the
/// currently-pinned PEM (if any) the rotation gate compares against.
/// `allow_rotation` controls whether a stored-pin mismatch is an error
/// (login) or a warning (ca trust). With `allow_rotation`, a stored pin that
/// cannot be parsed is also a warning, so that `auth ca trust` can replace
/// it; the fingerprint check or the confirmation still runs.
///
/// # Errors
///
/// Returns an error if the CA cannot be fetched, the fetched PEM cannot be
/// parsed, the stored pin cannot be parsed and `allow_rotation` is false, the
/// fingerprint does not match, the Operator declines in interactive mode, or no
/// fingerprint is provided in non-interactive mode.
pub async fn establish_ca_trust(
    server: &str,
    fingerprint_hint: Option<&str>,
    allow_rotation: bool,
    stored_pin: Option<&str>,
) -> Result<String> {
    use std::io::IsTerminal as _;

    let (fetched_pem, fetched_fp) = fetch_ca(server).await?;

    if let Some(stored_pem) = stored_pin {
        match pem_fingerprint(stored_pem) {
            Ok(stored_fp) if stored_fp != fetched_fp => {
                if !allow_rotation {
                    bail!(CliError::Other(format!(
                        "Controller CA has changed (stored: {stored_fp}, fetched: {fetched_fp}). \
                         Run 'uptrakit auth ca trust --server {server} --tofu={fetched_fp}' \
                         to update."
                    )));
                }
                eprintln!(
                    "Warning: CA fingerprint has changed (stored: {stored_fp}). \
                     Proceeding will update stored trust."
                );
            }
            Ok(_) => {}
            Err(_) if allow_rotation => {
                eprintln!(
                    "Warning: the stored CA pin is unreadable, so a change of the \
                     Controller CA cannot be detected. Proceeding will replace it."
                );
            }
            Err(e) => return Err(e),
        }
    }

    if let Some(expected) = fingerprint_hint {
        if fetched_fp != expected {
            bail!(CliError::Other(format!(
                "CA fingerprint mismatch: expected {expected}, got {fetched_fp}"
            )));
        }
    } else if !std::io::stdin().is_terminal() {
        bail!(CliError::Other(
            "--tofu requires interactive confirmation when no fingerprint is provided; \
             use --tofu=<fingerprint> for non-interactive use"
                .into()
        ));
    } else {
        let rotation_note = if stored_pin.is_some() {
            "\nWARNING: This will REPLACE the currently stored CA trust anchor.\n"
        } else {
            ""
        };
        eprintln!(
            "Controller CA fingerprint: {fetched_fp}\n{rotation_note}\
             WARNING: This cannot detect a man-in-the-middle attack. To verify securely,\n\
             obtain the fingerprint from the Dashboard (Global Settings) before running\n\
             this command and compare it to the value above. Use --tofu=<fingerprint> to\n\
             confirm without this prompt."
        );
        let answer = prompt("Trust this CA? [y/N]: ")?;
        return accept_confirmed_ca(&answer, fetched_pem);
    }

    Ok(fetched_pem)
}

/// Return `fetched_pem` only when the Operator's `answer` is `y` or `yes`, in
/// any letter case. The PEM is taken by value, so a caller that ignores a
/// refusal has no PEM left to store.
///
/// # Errors
///
/// Returns an error for every other answer, the empty one included.
fn accept_confirmed_ca(answer: &str, fetched_pem: String) -> Result<String> {
    if !matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes") {
        bail!(CliError::Other(
            "CA trust establishment aborted by user".into()
        ));
    }
    Ok(fetched_pem)
}

// `uptrakit auth` subcommands. `switch`, `list` and `remove` only touch the
// local profile store and ignore the global `--server`, `--token` and
// `--profile` values; `login` and the `ca` verbs use `--server`/`--profile` as
// selectors; `status` and `token` authenticate through the resolver. (A plain
// comment, not a doc comment: clap would print a doc comment as help text.)
#[non_exhaustive]
#[derive(Debug, Subcommand)]
pub enum AuthCommands {
    /// Login to the server via browser authorization
    Login {
        /// Trust the controller's CA on first use.
        /// Bare --tofu prompts interactively; --tofu=<FINGERPRINT> pins without prompting.
        #[arg(
            long,
            num_args = 0..=1,
            require_equals = true,
            value_name = "FINGERPRINT",
            default_missing_value = ""
        )]
        tofu: Option<String>,
    },
    /// Show current authentication status
    Status,
    /// Set the default auth profile
    Switch {
        /// Profile to make the default
        // Its clap id differs from the global `--profile`'s so the global is
        // never aliased.
        #[arg(id = "profile_name", value_name = "PROFILE")]
        name: ProfileName,
    },
    /// List stored auth profiles and pin-only CA entries
    List,
    /// Remove a stored auth profile (local only; does not revoke the Controller-side token)
    Remove {
        /// Profile to remove
        // The clap id differs from the global `--profile`'s so the global
        // is never aliased.
        #[arg(id = "profile_name", value_name = "PROFILE")]
        name: ProfileName,
    },
    /// API token management
    Token {
        #[command(subcommand)]
        command: TokenCommands,
    },
    /// CA trust management
    Ca {
        #[command(subcommand)]
        command: CaCommands,
    },
}

// `uptrakit auth ca` subcommands. All three are server-scoped: they act on every
// stored entry (full profile or pin-only) whose server matches the target, and
// they send no token.
#[non_exhaustive]
#[derive(Debug, Subcommand)]
pub enum CaCommands {
    /// Establish or rotate CA trust for a server (pins every stored entry for that server)
    Trust {
        /// Trust the controller's CA. Bare --tofu prompts interactively; --tofu=<FINGERPRINT> is non-interactive.
        #[arg(
            long,
            num_args = 0..=1,
            require_equals = true,
            value_name = "FINGERPRINT",
            default_missing_value = ""
        )]
        tofu: Option<String>,
    },
    /// Show stored CA trust status
    Status,
    /// Remove stored CA trust for a server (revert to system roots)
    Forget,
}

// `uptrakit auth token` subcommands; they authenticate through the resolver, so
// `--profile` selects whose Controller-side tokens are managed.
#[non_exhaustive]
#[derive(Debug, Subcommand)]
pub enum TokenCommands {
    /// Create a new API token
    Create {
        /// Token name
        #[arg(long)]
        name: String,
    },
    /// List API tokens
    List,
    /// Revoke an API token
    Revoke {
        /// Token ID to revoke
        id: Uuid,
    },
}

/// Run one `uptrakit auth` subcommand with the shared CLI context.
pub async fn dispatch(command: AuthCommands, ctx: &CliContext) -> Result<()> {
    match command {
        AuthCommands::Login { tofu } => {
            if ctx.insecure && tofu.is_some() {
                bail!(CliError::Other(
                    "--insecure and --tofu are mutually exclusive".into()
                ));
            }
            login(
                &ctx.dirs,
                ctx.server.as_deref(),
                ctx.profile.as_deref(),
                ctx.origins,
                ctx.insecure,
                tofu,
            )
            .await?;
        }
        AuthCommands::Status => {
            let resp = status(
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
        AuthCommands::Switch { name } => {
            switch(&ctx.dirs, name).await?;
        }
        AuthCommands::Remove { name } => {
            let notices = remove(&ctx.dirs, name).await?;
            crate::output::emit_notices(&notices, &mut std::io::stderr().lock())?;
        }
        AuthCommands::List => {
            let out = list(&ctx.dirs).await?;
            crate::output::emit(
                ctx.format,
                &out,
                &[],
                &mut std::io::stdout().lock(),
                &mut std::io::stderr().lock(),
            )?;
        }
        AuthCommands::Token { command } => match command {
            TokenCommands::Create { name } => {
                let resp = token_create(
                    &ctx.dirs,
                    &name,
                    ctx.server.as_deref(),
                    ctx.token.as_deref(),
                    ProfileSelection {
                        profile: ctx.profile.as_deref(),
                        origins: ctx.origins,
                    },
                    ctx.insecure,
                    ctx.request_timeout,
                )
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
            TokenCommands::List => {
                let resp = token_list(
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
            TokenCommands::Revoke { id } => {
                let resp = token_revoke(
                    &ctx.dirs,
                    &id,
                    ctx.server.as_deref(),
                    ctx.token.as_deref(),
                    ProfileSelection {
                        profile: ctx.profile.as_deref(),
                        origins: ctx.origins,
                    },
                    ctx.insecure,
                    ctx.request_timeout,
                )
                .await?;
                crate::output::print_output(ctx.format, &resp)?;
            }
        },
        AuthCommands::Ca { command } => match command {
            CaCommands::Trust { tofu } => {
                run_ca_trust(
                    &ctx.dirs,
                    ctx.server.as_deref(),
                    ctx.profile.as_deref(),
                    ctx.origins,
                    tofu,
                    &mut std::io::stderr(),
                )
                .await?;
            }
            CaCommands::Status => {
                run_ca_status(
                    &ctx.dirs,
                    ctx.server.as_deref(),
                    ctx.profile.as_deref(),
                    ctx.origins,
                    ctx.format,
                    &mut std::io::stdout(),
                    &mut std::io::stderr(),
                )
                .await?;
            }
            CaCommands::Forget => {
                run_ca_forget(
                    &ctx.dirs,
                    ctx.server.as_deref(),
                    ctx.profile.as_deref(),
                    ctx.origins,
                    &mut std::io::stderr(),
                )
                .await?;
            }
        },
    }
    Ok(())
}

/// Set the default auth profile. Prints nothing on success; ignores the global
/// `--server`, `--token` and `--profile` values.
pub async fn switch(dirs: &AppDirs, name: ProfileName) -> Result<()> {
    crate::store::switch_default_profile(dirs, name).await
}

/// Remove a stored auth profile, local only (the Controller-side token is not
/// revoked). Returns the stderr notice lines: none for a plain delete, one when
/// the profile's CA pin was kept as a renamed pin-only entry. Ignores the
/// global `--server`, `--token` and `--profile` values.
pub async fn remove(dirs: &AppDirs, name: ProfileName) -> Result<Vec<String>> {
    let outcome = crate::store::remove_profile(dirs, name.clone()).await?;
    Ok(match outcome {
        crate::store::RemoveOutcome::Deleted { .. } => Vec::new(),
        crate::store::RemoveOutcome::Degraded { survivor_name, .. } => vec![format!(
            "Removed profile '{name}'. Its CA pin was kept as pin-only entry '{survivor_name}'; \
             run `uptrakit auth ca forget --profile {survivor_name}` to drop it."
        )],
    })
}

/// One `auth list` row.
#[derive(Debug, Serialize)]
pub struct AuthListRow {
    /// Profile key.
    pub name: ProfileName,
    /// Server URL; absent for an orphaned credential.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// Login email; absent for pin-only entries and orphaned credentials.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Classification of the key across both store files.
    pub state: ProfileRowState,
    /// Whether this is the default profile.
    pub default: bool,
}

/// `auth list` output; serializes as a bare JSON/YAML array of rows.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct AuthListOutput {
    /// Rows in profile-key order.
    pub rows: Vec<AuthListRow>,
}

impl HumanOutput for AuthListOutput {
    fn to_human_string(&self) -> String {
        let mut out = String::new();
        for row in &self.rows {
            let marker = if row.default { '*' } else { ' ' };
            let annotation = match row.state {
                ProfileRowState::PinOnly => " (pin only)",
                ProfileRowState::PinOnlyStrayCredential => " (pin only, stray credential)",
                ProfileRowState::OrphanedCredential => " (orphaned credential)",
                ProfileRowState::NoToken => " (no token)",
                ProfileRowState::Ok => "",
            };
            out.push_str(&format!(
                "{marker} {} {} {}{annotation}\n",
                row.name,
                row.server.as_deref().unwrap_or("-"),
                row.email.as_deref().unwrap_or("-"),
            ));
        }
        out
    }
}

/// List every stored profile key across both store files, in key order.
/// Never emits token material.
pub async fn list(dirs: &AppDirs) -> Result<AuthListOutput> {
    let (config, credentials) = crate::store::load_store_locked(dirs).await?;
    let rows = classify_rows(&config, &credentials)
        .into_iter()
        .map(|(name, state)| {
            let profile = config.profiles.get(&name);
            AuthListRow {
                default: profile.is_some() && config.default_profile.as_ref() == Some(&name),
                server: profile.map(|p| p.server.clone()),
                email: profile.and_then(|p| p.email.clone()),
                name,
                state,
            }
        })
        .collect();
    Ok(AuthListOutput { rows })
}

/// Canonical string tag for `AuthorityStatus::Ok`, shared by the JSON
/// producer (`status()`, via [`authority_to_string`]) and the human-output
/// consumer (`AuthStatusOutput::to_human_string`) so the two sides cannot
/// drift apart.
const AUTHORITY_OK: &str = "ok";

/// Canonical string tag for `AuthorityStatus::Unavailable`. See
/// [`AUTHORITY_OK`].
const AUTHORITY_UNAVAILABLE: &str = "unavailable";

/// Maps the wire `AuthorityStatus` enum to the string tag stored on
/// [`AuthStatusOutput::authority`]. The sole conversion site — both the
/// producer in `status()` and the `to_human_string()` consumer compare
/// against [`AUTHORITY_OK`]/[`AUTHORITY_UNAVAILABLE`] rather than
/// hand-writing their own literals, so a typo on either side cannot
/// silently suppress the degraded-authority note.
fn authority_to_string(status: AuthorityStatus) -> &'static str {
    match status {
        AuthorityStatus::Ok => AUTHORITY_OK,
        AuthorityStatus::Unavailable => AUTHORITY_UNAVAILABLE,
    }
}

/// Serializable output for `auth status`.
#[derive(Debug, Serialize)]
pub struct AuthStatusOutput {
    pub server: String,
    pub first_name: String,
    pub last_name: String,
    pub email: String,
    pub user_id: Uuid,
    pub actions: Vec<String>,
    pub authority: String,
    pub ca_fingerprint: Option<String>,
}

impl HumanOutput for AuthStatusOutput {
    fn to_human_string(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("Server:      {}\n", self.server));
        out.push_str(&format!(
            "User:        {} {}\n",
            self.first_name, self.last_name
        ));
        out.push_str(&format!("Email:       {}\n", self.email));
        out.push_str(&format!("User ID:     {}\n", self.user_id));
        if !self.actions.is_empty() {
            out.push_str(&format!("Actions:     {}\n", self.actions.join(", ")));
        }
        if self.authority == AUTHORITY_UNAVAILABLE {
            out.push_str(
                "Authority:   unavailable — grants could not be resolved; the list above is empty\n",
            );
        }
        match &self.ca_fingerprint {
            Some(fp) => out.push_str(&format!("CA trust:    {fp}\n")),
            None => out.push_str("CA trust:    system roots\n"),
        }
        out
    }
}

/// Serializable output for `auth token create`.
#[derive(Debug, Serialize)]
pub struct TokenCreateOutput {
    pub id: Uuid,
    pub token: String,
}

impl HumanOutput for TokenCreateOutput {
    fn to_human_string(&self) -> String {
        let mut out = "Token created:\n".to_string();
        out.push_str(&format!("  ID:    {}\n", self.id));
        out.push_str(&format!("  Token: {}\n", self.token));
        out.push('\n');
        out.push_str("Store this token securely - it will not be shown again.\n");
        out
    }
}

/// Serializable output for `auth token list`.
#[derive(Debug, Serialize)]
pub struct TokenListOutput {
    pub tokens: Vec<TokenEntry>,
}

impl HumanOutput for TokenListOutput {
    fn to_human_string(&self) -> String {
        if self.tokens.is_empty() {
            return "No API tokens found.\n".to_string();
        }
        let mut out = format!("{:<38} {:<30} {:<25} STATUS\n", "ID", "NAME", "CREATED");
        for t in &self.tokens {
            let created = t
                .created_at
                .format(&Rfc3339)
                .unwrap_or_else(|_| t.created_at.to_string());
            out.push_str(&format!(
                "{:<38} {:<30} {:<25} {}\n",
                t.id, t.name, created, t.status,
            ));
        }
        out
    }
}

/// Status of an API token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenStatus {
    Active,
    Revoked,
}

impl std::fmt::Display for TokenStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Active => f.write_str("active"),
            Self::Revoked => f.write_str("revoked"),
        }
    }
}

/// A single token entry in `auth token list`.
#[derive(Debug, Serialize)]
pub struct TokenEntry {
    pub id: Uuid,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub status: TokenStatus,
}

/// Serializable output for `auth token revoke`.
#[derive(Debug, Serialize)]
pub struct TokenRevokeOutput {
    pub id: Uuid,
    pub revoked: bool,
}

impl HumanOutput for TokenRevokeOutput {
    fn to_human_string(&self) -> String {
        format!("Token {} revoked.\n", self.id)
    }
}

/// Where `login()` seeds its server-URL prompt from, and whether zeroconf
/// discovery should run. The rules are:
/// `--profile <name>` naming an existing entry seeds that entry's server;
/// a nonexistent explicit `--profile` in a store holding at least one full
/// profile seeds nothing and skips discovery (the collision-trap rule) —
/// unless the store is entirely pin-only, which is exempt and behaves like
/// a bare login; a bare login seeds from the default profile, else the
/// store's sole entry, else runs discovery like an empty store.
#[derive(Debug)]
enum LoginSeed {
    /// Seed the prompt with this stored server.
    Seeded(String),
    /// Prompt manually; run no discovery (the collision-trap rule).
    NoSeedManual,
    /// No seed; behave like a fully empty store (bare login / discovery).
    NoSeedDiscover,
}

fn bare_login_seed(config: &Config) -> LoginSeed {
    if let Some(default_name) = &config.default_profile
        && let Some(profile) = config.profiles.get(default_name)
    {
        return LoginSeed::Seeded(profile.server.clone());
    }
    if config.profiles.len() == 1
        && let Some((_, profile)) = config.profiles.iter().next()
    {
        return LoginSeed::Seeded(profile.server.clone());
    }
    LoginSeed::NoSeedDiscover
}

fn determine_login_seed(config: &Config, login_target: Option<&ProfileName>) -> LoginSeed {
    let Some(name) = login_target else {
        return bare_login_seed(config);
    };
    if let Some(profile) = config.profiles.get(name) {
        return LoginSeed::Seeded(profile.server.clone());
    }
    let has_full_profile = config.profiles.values().any(|p| p.email.is_some());
    if has_full_profile {
        return LoginSeed::NoSeedManual;
    }
    // Empty store, or all-pin-only store: behaves like bare login.
    bare_login_seed(config)
}

/// Login target = the global `--profile` flag ONLY. An env-sourced
/// `UPTRAKIT_PROFILE` is never parsed here (a malformed value is ignored
/// exactly like an unknown one) — `login()` separately emits a notice when
/// it is set without a `--profile` flag.
fn compute_login_target(
    profile_selection: Option<&str>,
    origins: GlobalOrigins,
) -> Result<Option<ProfileName>> {
    parse_profile_selection(
        profile_selection,
        if origins.profile == ArgOrigin::Flag {
            ArgOrigin::Flag
        } else {
            ArgOrigin::Absent
        },
    )
    .context_to()
}

/// Pre-flight `--server` mismatch: when the login target names an existing
/// entry and the resolved server disagrees with that entry's stored server,
/// fail before any CA fetch or device ceremony, naming the concrete source.
/// A pure function — proves the "no connection before this check" invariant
/// structurally, since it performs no I/O.
fn check_login_target_server_match(
    login_target: Option<&ProfileName>,
    config: &Config,
    server: &str,
    server_override: Option<&str>,
    origins: GlobalOrigins,
) -> Result<()> {
    let Some(name) = login_target else {
        return Ok(());
    };
    let Some(existing) = config.profiles.get(name) else {
        return Ok(());
    };
    if existing.server == server {
        return Ok(());
    }
    let source_desc = if server_override.is_some() {
        match origins.server {
            ArgOrigin::Env => "UPTRAKIT_SERVER",
            _ => "--server",
        }
    } else {
        "the server URL entered at the prompt"
    };
    bail!(CliError::Other(format!(
        "profile '{name}' is stored for server '{}', but {source_desc} resolved to '{server}'; \
         drop the override to reuse the stored server, or run `uptrakit auth remove {name}` \
         first to change it",
        existing.server
    )))
}

/// Ask for the server URL and pass the answer through the capture gate. An
/// empty answer takes `stored`, the URL that the prompt proposes.
fn prompt_server_url(stored: Option<&str>) -> Result<String> {
    let input = match stored {
        Some(stored) => prompt(&format!("Server URL [{stored}]: "))?,
        None => prompt("Server URL: ")?,
    };
    let raw = if input.is_empty() {
        stored.unwrap_or_default()
    } else {
        &input
    };
    capture_server_url(raw, ServerUrlSource::Prompt).context_to()
}

/// Pass the URL of a discovered Controller through the capture gate.
fn capture_discovered_url(controller: &uptrakit_zeroconf::DiscoveredController) -> Result<String> {
    capture_server_url(&controller.url, ServerUrlSource::Discovery).context_to()
}

/// Resolve the server of a login, step 2 of [`login`]: the override, else
/// the seeded or bare prompt, else zeroconf discovery through `discover`.
/// Returns the server in its normalized form and the accepted discovery
/// result, if any. `interactive` is whether stdin is a terminal.
/// `show_tofu_tip` prints the manual-entry trust tip when discovery finds
/// nothing.
async fn resolve_login_server<D, Fut>(
    server_override: Option<&str>,
    origins: GlobalOrigins,
    seed: LoginSeed,
    show_tofu_tip: bool,
    interactive: bool,
    discover: D,
) -> Result<(String, Option<uptrakit_zeroconf::DiscoveredController>)>
where
    D: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Option<uptrakit_zeroconf::DiscoveredController>>>,
{
    let mut discovered: Option<uptrakit_zeroconf::DiscoveredController> = None;
    let server = if let Some(raw) = server_override {
        let source = match origins.server {
            ArgOrigin::Env => ServerUrlSource::Env,
            _ => ServerUrlSource::Flag,
        };
        capture_server_url(raw, source).context_to()?
    } else {
        match seed {
            LoginSeed::Seeded(stored) => prompt_server_url(Some(&stored))?,
            LoginSeed::NoSeedManual => prompt_server_url(None)?,
            LoginSeed::NoSeedDiscover => {
                if !interactive {
                    bail!(CliError::Other(
                        "no server configured; pass --server <url> (and --tofu=<fingerprint> \
                     for non-interactive CA pinning) — zeroconf discovery requires an \
                     interactive terminal"
                            .into()
                    ));
                }
                match discover().await? {
                    Some(controller) => {
                        let normalized = capture_discovered_url(&controller)?;
                        discovered = Some(controller);
                        normalized
                    }
                    None => {
                        // Hint only where its advice is actionable: --tofu is rejected
                        // alongside --insecure at dispatch, and with --tofu the pin
                        // already applies.
                        if show_tofu_tip {
                            eprintln!(
                                "Tip: manual entry uses the CA pin stored for that server, if \
                                 any, otherwise system trust roots; pass --tofu to pin a \
                                 self-hosted Controller's CA."
                            );
                        }
                        prompt_server_url(None)?
                    }
                }
            }
        }
    };
    Ok((server, discovered))
}

/// Interactive login flow using device authorization (RFC 8628).
///
/// 1. Resolve the login target from `--profile` only (env is ignored).
/// 2. Prompt for server URL, seeded per [`determine_login_seed`].
/// 3. Pre-flight: abort if the target's stored server disagrees with the
///    resolved server, before any network I/O.
/// 4. Resolve the candidate CA pin from same-server profiles; optionally
///    establish fresh TOFU trust before the OAuth flow.
/// 5. POST /api/v1/oauth/device_authorization — get device_code, user_code, verification_uri
/// 6. Open verification_uri_complete in browser; print user_code + plain verification_uri
/// 7. Poll /api/v1/oauth/token with RFC error-code parsing until authorized/denied/expired
/// 8. Persist the profile (server, email, resolved CA pin) and its token in one
///    locked write and make it the default profile; nothing is written before
///    this step
pub async fn login(
    dirs: &AppDirs,
    server_override: Option<&str>,
    profile_selection: Option<&str>,
    origins: GlobalOrigins,
    insecure: bool,
    tofu: Option<String>,
) -> Result<()> {
    let config = load_config(dirs).await?;
    use std::io::IsTerminal as _;

    let login_target = compute_login_target(profile_selection, origins)?;
    if origins.profile == ArgOrigin::Env {
        eprintln!(
            "Note: UPTRAKIT_PROFILE is ignored by `auth login`; pass --profile <name> to \
             select a login target."
        );
    }

    let seed = determine_login_seed(&config, login_target.as_ref());

    let (server, discovered) = resolve_login_server(
        server_override,
        origins,
        seed,
        tofu.is_none() && !insecure,
        std::io::stdin().is_terminal(),
        crate::discovery::discover_server_interactive,
    )
    .await?;

    if server.is_empty() {
        bail!(CliError::Other("server URL is required".into()));
    }

    // Pre-flight --server mismatch, before any CA fetch or device ceremony.
    check_login_target_server_match(
        login_target.as_ref(),
        &config,
        &server,
        server_override,
        origins,
    )?;

    // TOFU: establish CA trust before OAuth flow.
    // None=no TOFU, ""=interactive prompt, "fp"=non-interactive fingerprint.
    // A discovery-accepted server implies TOFU (interactive ceremony) unless
    // --insecure was given (--insecure + --tofu is rejected in dispatch()).
    let effective_tofu = if discovered.is_some() && !insecure && tofu.is_none() {
        Some(String::new())
    } else {
        tofu
    };

    // Candidate-pin collection: every profile whose normalized server
    // matches the login target contributes one trust domain. When the login
    // target itself already carries its own pin, that pin applies directly
    // (a disagreeing sibling is never consulted). The in-lock write recheck
    // recomputes this via the same helper so the two can never diverge.
    let candidate_pin =
        crate::client::candidate_pin_for_login(&config, login_target.as_ref(), &server)?;

    let mut resolved_pin = candidate_pin.clone();
    let mut newly_established_pin = false;

    if let Some(raw) = effective_tofu {
        let fp_hint = if raw.is_empty() {
            None
        } else {
            Some(parse_fingerprint(&raw)?)
        };

        // Discovery pre-step: consistency cross-check of the advertised CA
        // fingerprint against the CA the server actually serves. Hard-fails
        // only when no explicit --tofu fingerprint outranks the
        // advertisement; emits at most one advisory line. The trust decision
        // itself is always made by establish_ca_trust below.
        if let Some(advertised) = discovered
            .as_ref()
            .and_then(|d| d.ca_fingerprint.as_deref())
        {
            let (_pem, fetched_fp) = fetch_ca(&server).await?;
            match crate::discovery::cross_check_advertised(
                Some(advertised),
                &fetched_fp,
                fp_hint.is_some(),
            ) {
                crate::discovery::CrossCheck::Ok => {}
                crate::discovery::CrossCheck::Warn(msg) => eprintln!("Warning: {msg}"),
                crate::discovery::CrossCheck::Fail(msg) => bail!(CliError::Other(msg)),
            }
        }

        let pem = establish_ca_trust(&server, fp_hint.as_deref(), false, candidate_pin.as_deref())
            .await?;
        resolved_pin = Some(pem);
        newly_established_pin = true;
    }

    let host = hostname::get()
        .map(|h| h.to_string_lossy().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    let date = chrono_date();
    let client_name = format!("cli-{host}-{date}-{}", client_name_suffix());

    let client =
        UptrakitClient::new(&server, None, insecure, resolved_pin.as_deref(), None).context_to()?;

    let start_resp = client
        .oauth_device_authorization(&DeviceAuthorizationRequest::new(
            CLI_CLIENT_ID.to_string(),
            None,
            Some(client_name.clone()),
        ))
        .await
        .context_to()?;

    print_browser_instructions(&start_resp, insecure);

    eprintln!("  Waiting for authorization...");

    let access_token = poll_for_token(&client, &start_resp).await?;

    let identity_client = UptrakitClient::new(
        &server,
        Some(access_token.expose_secret()),
        insecure,
        resolved_pin.as_deref(),
        None,
    )
    .context_to()?;
    // Post-grant: poll_for_token already succeeded, so a live, non-expiring
    // `api_tokens` row named `client_name` now exists Controller-side. Every
    // abort from here on must warn about that orphan before propagating —
    // there is no other point in the flow that will ever mention it again.
    let user = match identity_client.me().await.context_to() {
        Ok(user) => user,
        Err(err) => {
            // Identity is not yet known here, so the remedy can only defer
            // to the next successful login.
            for line in orphan_token_warning_lines(&client_name, &OrphanForm::Deferred, origins) {
                eprintln!("{line}");
            }
            return Err(err);
        }
    };
    let canonical_email = MaskedEmail::canonical_form(&user.email);

    // The write prints the displaced-token notice through this sink under
    // the store lock, before it overwrites the token.
    let mut notice_to_stderr = |line: &str| eprintln!("{line}");
    if let Err(err) = write_login_result(
        dirs,
        &server,
        login_target.as_ref(),
        &canonical_email,
        LoginPins {
            candidate: candidate_pin.as_deref(),
            resolved: resolved_pin.as_deref(),
        },
        access_token,
        &mut notice_to_stderr,
    )
    .await
    {
        // Identity is known here; name the surviving profile directly
        // when a full same-server same-identity profile still resolves
        // against the pre-grant config snapshot, keyed on identity (not
        // just server) since a same-server profile for a different
        // identity can neither see nor revoke this orphan.
        let form = compute_orphan_form(&config, &server, &canonical_email);
        for line in orphan_token_warning_lines(&client_name, &form, origins) {
            eprintln!("{line}");
        }
        return Err(err);
    }

    eprintln!();
    if newly_established_pin {
        eprintln!("Controller CA trusted and stored. Future connections will use the pinned CA.");
    }
    println!("Logged in to {} successfully.", server);
    println!("API token stored locally (name: {}).", client_name);
    Ok(())
}

fn print_browser_instructions(start_resp: &DeviceAuthorizationResponse, insecure: bool) {
    eprintln!();
    eprintln!("  Open this URL in your browser:");
    eprintln!("  {}", start_resp.verification_uri);
    eprintln!();
    eprintln!("  And enter this code: {}", start_resp.user_code);
    eprintln!();

    let url_to_open = &start_resp.verification_uri_complete;
    if let Err(e) = validate_url_scheme(url_to_open, insecure) {
        eprintln!("  (URL validation failed: {})", e);
        eprintln!("  Please verify and open the URL above manually.");
        eprintln!();
    } else if let Err(e) = open_url(url_to_open) {
        eprintln!("  (Could not open browser automatically: {})", e);
        eprintln!("  Please open the URL above manually.");
        eprintln!();
    }
}

async fn poll_for_token(
    client: &UptrakitClient,
    start_resp: &DeviceAuthorizationResponse,
) -> Result<SecretString> {
    let started = std::time::Instant::now();
    let timeout = std::time::Duration::from_secs(start_resp.expires_in);
    let mut interval = u64::try_from(start_resp.interval.max(1)).unwrap_or(5);

    loop {
        tokio::time::sleep(std::time::Duration::from_secs(interval)).await;

        if started.elapsed() > timeout {
            bail!(CliError::Other(
                "authorization request expired, please run again".into()
            ));
        }

        let req = OAuthTokenRequest::new(
            DEVICE_CODE_GRANT.to_string(),
            Some(start_resp.device_code.clone()),
            Some(CLI_CLIENT_ID.to_string()),
        );

        match client.oauth_token(&req).await {
            Ok(resp) => return Ok(SecretString::new(resp.access_token)),
            Err(e) => match e.current_context() {
                ClientError::OAuthError(err_resp) => match &err_resp.error {
                    OAuthErrorCode::AuthorizationPending => continue,
                    OAuthErrorCode::SlowDown => {
                        let bumped = err_resp
                            .interval
                            .and_then(|i| u64::try_from(i).ok())
                            .unwrap_or_else(|| interval.saturating_add(5));
                        interval = bumped;
                        continue;
                    }
                    OAuthErrorCode::AccessDenied => {
                        bail!(CliError::Other("authorization denied by operator".into()));
                    }
                    OAuthErrorCode::ExpiredToken => {
                        bail!(CliError::Other(
                            "authorization request expired, please run again".into()
                        ));
                    }
                    OAuthErrorCode::InvalidGrant
                    | OAuthErrorCode::InvalidClient
                    | OAuthErrorCode::InvalidRequest
                    | OAuthErrorCode::UnsupportedGrantType => {
                        bail!(CliError::Other(format!(
                            "CLI/server version mismatch: {}",
                            err_resp.error.as_str()
                        )));
                    }
                    OAuthErrorCode::ServerError => {
                        bail!(CliError::Other(
                            "server-side error, please try again".into()
                        ));
                    }
                    OAuthErrorCode::Other(s) => {
                        bail!(CliError::Other(format!("unexpected OAuth error: {s}")));
                    }
                    _ => {
                        tracing::warn!(
                            error_code = err_resp.error.as_str(),
                            "received unknown OAuth error code from server"
                        );
                        bail!(CliError::Other(format!(
                            "unexpected OAuth error: {}",
                            err_resp.error.as_str()
                        )));
                    }
                },
                ClientError::RateLimited {
                    retry_after_seconds,
                } => {
                    let delay = *retry_after_seconds;
                    tokio::time::sleep(std::time::Duration::from_secs(delay.unwrap_or(interval)))
                        .await;
                    continue;
                }
                _ => return Err(e.context_to()),
            },
        }
    }
}

/// Where a successful login's identity/token get written in the locked
/// store. Determined post-`/auth/me`, inside the lock, against re-read
/// state — never from a stale pre-lock snapshot.
#[derive(Debug)]
enum LoginWriteTarget {
    /// Same identity already stored at this server under this name: keep
    /// the name, refresh the token (and pin, if any resolved).
    Refresh(ProfileName),
    /// No existing row at this key: create a fresh full profile.
    Create(ProfileName),
    /// Existing row at this key is pin-only (no `email`) for the same
    /// server: absorb it in place, upgrading it to a full profile.
    UpgradePinOnly(ProfileName),
}

impl LoginWriteTarget {
    fn name(&self) -> &ProfileName {
        match self {
            Self::Refresh(n) | Self::Create(n) | Self::UpgradePinOnly(n) => n,
        }
    }
}

/// Finds the profile (if any) already storing this identity. An identity is
/// the pair (normalized server, canonical email), so the same email on another
/// Controller is a different identity.
fn find_identity_at_server(
    config: &Config,
    server: &str,
    canonical_email: &str,
) -> Option<ProfileName> {
    config.profiles.iter().find_map(|(name, profile)| {
        let email = profile.email.as_ref()?;
        (profile.server == server && MaskedEmail::canonical_form(email) == canonical_email)
            .then(|| name.clone())
    })
}

/// Determines the write target for a successful login, applying the naming
/// and collision rules verbatim: same-identity-same-server refreshes in
/// place; an explicit `--profile` naming a different identity, or a
/// derived/explicit name already claimed by a different identity, hard
/// errors; a same-server pin-only entry at the target key is upgraded in
/// place, preserving its pin. Must be called against freshly re-read store
/// state (i.e. from inside the lock), never a pre-lock snapshot.
fn determine_login_write_target(
    config: &Config,
    login_target: Option<&ProfileName>,
    canonical_email: &str,
    server: &str,
) -> Result<LoginWriteTarget> {
    if let Some(explicit) = login_target {
        match config.profiles.get(explicit) {
            Some(existing) => match &existing.email {
                Some(existing_email) => {
                    let existing_canonical = MaskedEmail::canonical_form(existing_email);
                    if existing_canonical == canonical_email && existing.server == server {
                        Ok(LoginWriteTarget::Refresh(explicit.clone()))
                    } else {
                        bail!(CliError::Other(format!(
                            "profile '{explicit}' is already logged in as a different identity; \
                             never overwrite another identity's token — run \
                             `uptrakit auth remove {explicit}` first, or omit --profile to use \
                             its own name"
                        )))
                    }
                }
                None => {
                    if existing.server == server {
                        if let Some(other) =
                            find_identity_at_server(config, server, canonical_email)
                        {
                            bail!(CliError::Other(format!(
                                "identity '{canonical_email}' is already stored under profile '{other}'; \
                                 run `uptrakit auth login --profile {other}` to refresh it, or \
                                 `uptrakit auth remove {other}` first to rename it"
                            )))
                        }
                        Ok(LoginWriteTarget::UpgradePinOnly(explicit.clone()))
                    } else {
                        // Defensive only: check_login_target_server_match already
                        // rejects an explicit --profile/--server mismatch before
                        // login starts. Never expected to be reached.
                        bail!(CliError::Other(format!(
                            "profile '{explicit}' is pinned for a different server ('{}'); this \
                             should have been rejected before login started — run \
                             `uptrakit auth remove {explicit}` first",
                            existing.server
                        )))
                    }
                }
            },
            None => {
                if let Some(other) = find_identity_at_server(config, server, canonical_email) {
                    bail!(CliError::Other(format!(
                        "identity '{canonical_email}' is already stored under profile '{other}'; \
                         run `uptrakit auth login --profile {other}` to refresh it, or \
                         `uptrakit auth remove {other}` first to rename it"
                    )))
                }
                Ok(LoginWriteTarget::Create(explicit.clone()))
            }
        }
    } else if let Some(existing_name) = find_identity_at_server(config, server, canonical_email) {
        Ok(LoginWriteTarget::Refresh(existing_name))
    } else {
        let (host, port) = crate::store::parse_host_port(server)?;
        let derived = derive_default_profile_name(canonical_email, &host, port);
        match config.profiles.get(&derived) {
            None => Ok(LoginWriteTarget::Create(derived)),
            Some(existing) => match &existing.email {
                Some(existing_email) => {
                    let existing_canonical = MaskedEmail::canonical_form(existing_email);
                    if existing_canonical == canonical_email && existing.server == server {
                        Ok(LoginWriteTarget::Refresh(derived))
                    } else {
                        bail!(CliError::Other(format!(
                            "derived profile name '{derived}' is already used by a different \
                             identity; pass --profile <name> to choose a different name, or \
                             `uptrakit auth remove {derived}` first"
                        )))
                    }
                }
                None => {
                    if existing.server == server {
                        Ok(LoginWriteTarget::UpgradePinOnly(derived))
                    } else {
                        bail!(CliError::Other(format!(
                            "derived profile name '{derived}' is already pinned for a different \
                             server ('{}'); pass --profile <name> to choose a different name, or \
                             `uptrakit auth remove {derived}` first",
                            existing.server
                        )))
                    }
                }
            },
        }
    }
}

/// The two CA pins of a login run that the login write reads.
#[derive(Debug, Clone, Copy)]
struct LoginPins<'a> {
    /// The candidate pin that the run collected before the grant.
    candidate: Option<&'a str>,
    /// The pin that the run resolved and connected with.
    resolved: Option<&'a str>,
}

/// The displaced-token notice for the store key `displaced`. The login
/// prints it before it writes its own token over the token at that key.
fn displaced_token_notice(displaced: &ProfileName) -> String {
    format!(
        "Note: profile '{displaced}' holds a token that this login now overwrites in the \
         local store; that token remains live on the Controller and can no longer be \
         listed or revoked from here. If it was your own identity, run \
         `uptrakit auth token list --profile {displaced}` to find and revoke it (it appears \
         as an extra cli-{{host}}-{{date}}-{{6-hex}} entry); a different identity's token \
         is not visible through this store."
    )
}

/// The single locked read-modify-write that persists a successful login:
/// re-reads the store, re-checks the trust-state precondition against the
/// pre-grant candidate pin (`pins.candidate`), re-runs naming/collision determination
/// against the re-read state, and writes config + credentials atomically.
/// Nothing is persisted if any check fails.
///
/// The same write deletes every pin-only entry for `server`: such an entry
/// exists only while no full profile for its server does. The login already
/// carries its pin through the candidate-pin collection. A stray credential
/// under the deleted entry's key is a live token, so it stays in the store and
/// becomes an orphaned credential.
///
/// When the target key holds a token that no profile owns, the write gives
/// the displaced-token notice to `notice` under the lock, before the store
/// write. The result is the name of the written profile.
async fn write_login_result(
    dirs: &AppDirs,
    server: &str,
    login_target: Option<&ProfileName>,
    canonical_email: &str,
    pins: LoginPins<'_>,
    access_token: SecretString,
    notice: &mut dyn FnMut(&str),
) -> Result<ProfileName> {
    let server = server.to_string();
    let canonical_email = canonical_email.to_string();
    let login_target = login_target.cloned();
    let candidate_pin = pins.candidate.map(str::to_string);
    let resolved_pin = pins.resolved.map(str::to_string);

    with_locked_store(
        dirs,
        WriteOrder::CredentialsFirst,
        move |mut config, mut credentials| {
            // Re-derive the candidate exactly as the pre-grant path did, via
            // the same `candidate_pin_for_login` helper: the login target's own
            // pin short-circuits the carve-out (a disagreeing sibling is not
            // consulted), so the recheck compares the run-collected candidate
            // against a candidate recomputed under the identical rule against
            // the freshly re-read store. A raw `server_scoped_pin` scan here
            // would instead bail on an ordinary, spec-tolerated store (target
            // profile plus a disagreeing sibling at the same server), orphaning
            // a freshly minted token on every attempt. This branch fires only
            // when a concurrent `ca trust`/`ca forget` genuinely changed the
            // target's candidate set.
            let reread_pin =
                crate::client::candidate_pin_for_login(&config, login_target.as_ref(), &server)?;
            if reread_pin != candidate_pin {
                bail!(CliError::Other(format!(
                    "controller CA trust for '{server}' changed while logging in (a concurrent \
                 `auth ca trust`/`auth ca forget` raced this login); nothing was stored — run \
                 `uptrakit auth login` again"
                )));
            }

            let target = determine_login_write_target(
                &config,
                login_target.as_ref(),
                &canonical_email,
                &server,
            )?;
            let target_name = target.name().clone();

            let pre_write_rows = classify_rows(&config, &credentials);
            if let Some(
                ProfileRowState::OrphanedCredential | ProfileRowState::PinOnlyStrayCredential,
            ) = pre_write_rows.get(&target_name)
            {
                notice(&displaced_token_notice(&target_name));
            }

            let write_pin = resolved_pin.or_else(|| match &target {
                LoginWriteTarget::Create(_) => None,
                LoginWriteTarget::Refresh(_) | LoginWriteTarget::UpgradePinOnly(_) => config
                    .profiles
                    .get(&target_name)
                    .and_then(|p| p.ca_pem.clone()),
            });

            config
                .profiles
                .retain(|_, profile| profile.email.is_some() || profile.server != server);
            config.profiles.insert(
                target_name.clone(),
                ProfileConfig::new(server.clone(), Some(canonical_email.clone()), write_pin),
            );
            config.default_profile = Some(target_name.clone());
            credentials
                .tokens
                .insert(target_name.clone(), ProfileCredential::new(access_token));

            Ok((config, credentials, target_name))
        },
    )
    .await
}

/// Show current authentication status.
pub async fn status(
    dirs: &AppDirs,
    server_override: Option<&str>,
    token_override: Option<&str>,
    profile: Option<&str>,
    origins: GlobalOrigins,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<AuthStatusOutput> {
    let (client, effective_pin) = authenticated_client_with_pin(
        dirs,
        server_override,
        token_override,
        profile,
        origins,
        insecure,
        request_timeout,
    )
    .await?;
    let server = client.base_url().to_string();

    let user = client.me().await.context_to()?;

    let actions = user.actions.clone();
    let authority = authority_to_string(user.authority).to_string();

    let ca_fingerprint = if insecure {
        None
    } else {
        match effective_pin.as_deref() {
            None => None,
            Some(pem) => Some(pem_fingerprint(pem).map_err(|e| {
                e.attach(format!(
                    "stored CA PEM is unparseable; run 'uptrakit auth ca trust --server {server}' \
                     to re-establish"
                ))
            })?),
        }
    };

    Ok(AuthStatusOutput {
        server,
        first_name: user.first_name,
        last_name: user.last_name,
        email: user.email,
        user_id: user.id,
        actions,
        authority,
        ca_fingerprint,
    })
}

/// Create a new API token.
pub async fn token_create(
    dirs: &AppDirs,
    name: &str,
    server_override: Option<&str>,
    token_override: Option<&str>,
    selection: ProfileSelection<'_>,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<TokenCreateOutput> {
    let client = authenticated_client_with(
        dirs,
        server_override,
        token_override,
        selection.profile,
        selection.origins,
        insecure,
        request_timeout,
    )
    .await?;

    let resp = client
        .create_api_token(&CreateApiTokenRequest {
            name: name.to_string(),
        })
        .await
        .context_to()?;

    let id = resp.id;
    let new_token = resp.token.expose_secret().to_string();

    Ok(TokenCreateOutput {
        id,
        token: new_token,
    })
}

/// List API tokens.
pub async fn token_list(
    dirs: &AppDirs,
    server_override: Option<&str>,
    token_override: Option<&str>,
    profile: Option<&str>,
    origins: GlobalOrigins,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<TokenListOutput> {
    let client = authenticated_client_with(
        dirs,
        server_override,
        token_override,
        profile,
        origins,
        insecure,
        request_timeout,
    )
    .await?;

    let resp = client.list_api_tokens().await.context_to()?;

    let entries: Vec<TokenEntry> = resp
        .tokens
        .iter()
        .map(|t| {
            let status = if t.revoked_at.is_some() {
                TokenStatus::Revoked
            } else {
                TokenStatus::Active
            };
            TokenEntry {
                id: t.id,
                name: t.name.clone(),
                created_at: t.created_at,
                status,
            }
        })
        .collect();

    Ok(TokenListOutput { tokens: entries })
}

/// Revoke an API token.
pub async fn token_revoke(
    dirs: &AppDirs,
    id: &Uuid,
    server_override: Option<&str>,
    token_override: Option<&str>,
    selection: ProfileSelection<'_>,
    insecure: bool,
    request_timeout: Option<std::time::Duration>,
) -> Result<TokenRevokeOutput> {
    let client = authenticated_client_with(
        dirs,
        server_override,
        token_override,
        selection.profile,
        selection.origins,
        insecure,
        request_timeout,
    )
    .await?;

    client.revoke_api_token(id).await.context_to()?;

    Ok(TokenRevokeOutput {
        id: *id,
        revoked: true,
    })
}

/// Pre-lock result of `auth ca trust`: the target and the confirmed pin.
/// Carries no match information; the write branch is re-derived under the
/// store lock by [`commit_ca_trust`].
#[derive(Debug)]
pub(crate) struct StagedCaTrust {
    /// Normalized target server.
    pub server: String,
    /// The CA PEM that the confirmation ceremony accepted.
    pub pem: String,
}

/// Pre-lock half of `auth ca trust`: validate the target, fetch the CA and
/// run the confirmation. Reads only `config`; writes nothing.
pub(crate) async fn stage_ca_trust(
    config: &Config,
    target: Option<String>,
    tofu: Option<String>,
) -> Result<StagedCaTrust> {
    let server = target.ok_or_else(|| report!(CliError::NoCaTrustTarget))?;

    let matches: Vec<&ProfileConfig> = config
        .profiles
        .values()
        .filter(|p| p.server == server)
        .collect();
    if matches.is_empty() && tofu.is_none() {
        bail!(CliError::NoCaPinToRotate { server });
    }

    let fp_hint = match tofu {
        None => None,
        Some(s) if s.is_empty() => None,
        Some(s) => Some(parse_fingerprint(&s)?),
    };

    // The first pin that parses feeds the rotation warning, so a damaged pin
    // sorting first cannot hide a healthy one; with none parseable, the first
    // pin lets `establish_ca_trust` give its unreadable-pin warning.
    let pins: Vec<&str> = matches.iter().filter_map(|p| p.ca_pem.as_deref()).collect();
    let stored_pin = pins
        .iter()
        .find(|pem| pem_fingerprint(pem).is_ok())
        .or_else(|| pins.first())
        .copied();

    let pem = establish_ca_trust(&server, fp_hint.as_deref(), true, stored_pin).await?;
    Ok(StagedCaTrust { server, pem })
}

/// Locked half of `auth ca trust`: write the confirmed pin and return the
/// success line (built after the write).
pub(crate) async fn commit_ca_trust(dirs: &AppDirs, staged: StagedCaTrust) -> Result<Vec<String>> {
    let outcome = crate::store::apply_server_trust(dirs, staged.server.clone(), staged.pem).await?;
    let line = match outcome {
        TrustOutcome::Rotated { names } => {
            let joined = names
                .iter()
                .map(ProfileName::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "Controller CA trusted and stored for {} profile(s) on {}: {joined}.",
                names.len(),
                staged.server
            )
        }
        TrustOutcome::CreatedPinOnly { name } => format!(
            "Controller CA trusted and stored as pin-only entry '{name}' for {}.",
            staged.server
        ),
    };
    Ok(vec![line])
}

/// Full `auth ca trust` run: notices and the success line go to `err`;
/// stdout stays empty.
pub async fn run_ca_trust<E: std::io::Write>(
    dirs: &AppDirs,
    server_raw: Option<&str>,
    profile_raw: Option<&str>,
    origins: GlobalOrigins,
    tofu: Option<String>,
    err: &mut E,
) -> Result<()> {
    let (config, target) = load_ca_target(dirs, server_raw, profile_raw, origins).await?;
    crate::output::emit_notices(&target.notices, err)?;
    let staged = stage_ca_trust(&config, target.server, tofu).await?;
    let lines = commit_ca_trust(dirs, staged).await?;
    crate::output::emit_notices(&lines, err)?;
    Ok(())
}

/// Server-scoped target of the CA verbs.
#[derive(Debug)]
pub(crate) struct CaTarget {
    /// Normalized target server; `None` when no selector is given and no
    /// default profile exists.
    pub server: Option<String>,
    /// Notice lines for stderr (the Server-wins ignored-env notice).
    pub notices: Vec<String>,
}

/// Resolve the server the CA verbs act on from `--server` / `--profile` /
/// the default profile. Pure: callers pass the `Config` they loaded. These
/// verbs send no token, so `--server` is always a selector here.
pub(crate) fn resolve_ca_target(
    config: &Config,
    server_raw: Option<&str>,
    profile_raw: Option<&str>,
    origins: GlobalOrigins,
) -> Result<CaTarget> {
    let mut notices = Vec::new();

    let server_sel = match server_raw {
        Some(raw) => {
            let source = if origins.server == ArgOrigin::Env {
                ServerUrlSource::Env
            } else {
                ServerUrlSource::Flag
            };
            Some(capture_server_url(raw, source).context_to()?)
        }
        None => None,
    };

    let mut profile_sel: Option<(String, String)> = None;
    if let Some(raw) = profile_raw {
        if let Some((key, entry)) = config.profiles.iter().find(|(k, _)| k.as_str() == raw) {
            profile_sel = Some((key.as_str().to_string(), entry.server.clone()));
        } else if origins.profile == ArgOrigin::Env
            && origins.server == ArgOrigin::Flag
            && let Some(server) = &server_sel
        {
            // Server-wins: an unknown env-sourced profile name yields to an
            // explicit --server flag (even a malformed env value).
            notices.push(format!(
                "Notice: ignoring UPTRAKIT_PROFILE={raw}: no stored profile has that name; \
                 using the --server target {server}."
            ));
        } else if let Some(name) =
            parse_profile_selection(Some(raw), origins.profile).context_to()?
        {
            return Err(crate::store::unknown_profile_error(config, &name));
        }
    }

    let server = match (profile_sel, server_sel) {
        (Some((name, profile_server)), Some(server)) => {
            if profile_server != server {
                let profile_source =
                    crate::client::origin_label(origins.profile, "--profile", "UPTRAKIT_PROFILE");
                let server_source =
                    crate::client::origin_label(origins.server, "--server", "UPTRAKIT_SERVER");
                bail!(CliError::CaSelectorConflict {
                    profile_source,
                    name,
                    profile_server,
                    server_source,
                    server,
                });
            }
            Some(server)
        }
        (Some((_, profile_server)), None) => Some(profile_server),
        (None, Some(server)) => Some(server),
        (None, None) => config
            .default_profile
            .as_ref()
            .and_then(|name| config.profiles.get(name))
            .map(|p| p.server.clone()),
    };

    Ok(CaTarget { server, notices })
}

/// Load `config.json` under a shared lock and resolve the CA target from it
/// with [`resolve_ca_target`].
pub(crate) async fn load_ca_target(
    dirs: &AppDirs,
    server_raw: Option<&str>,
    profile_raw: Option<&str>,
    origins: GlobalOrigins,
) -> Result<(Config, CaTarget)> {
    let config = load_config(dirs).await?;
    let target = resolve_ca_target(&config, server_raw, profile_raw, origins)?;
    Ok((config, target))
}

/// Pin state of one profile in `auth ca status`.
#[non_exhaustive]
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaPinState {
    /// The profile pins a Controller CA.
    Pinned,
    /// The profile pins nothing; system roots are used.
    SystemRoots,
}

/// One `auth ca status` row.
#[derive(Debug, Serialize)]
pub struct CaStatusRow {
    /// Profile key (full or pin-only).
    pub name: ProfileName,
    /// Stored server of the profile.
    pub server: String,
    /// Whether the profile pins a CA.
    pub state: CaPinState,
    /// SHA-256 fingerprint of the pinned CA; absent for system roots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
}

/// `auth ca status` output. Serializes as the bare row array; `target` is
/// for the human rendering only.
#[derive(Debug)]
pub struct CaStatusOutput {
    /// Rows in profile-key order.
    pub rows: Vec<CaStatusRow>,
    /// Resolved target server, if any.
    pub target: Option<String>,
}

impl Serialize for CaStatusOutput {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        self.rows.serialize(serializer)
    }
}

impl HumanOutput for CaStatusOutput {
    fn to_human_string(&self) -> String {
        if self.rows.is_empty() {
            return match &self.target {
                Some(server) => format!(
                    "No stored profile matches {server}; connections to it use system roots.\n"
                ),
                None => "CA trust:    system roots\n".to_string(),
            };
        }
        let mut out = String::new();
        for row in &self.rows {
            out.push_str(&format!(
                "{}  {}  {}\n",
                row.name,
                row.server,
                row.fingerprint.as_deref().unwrap_or("system roots"),
            ));
        }
        out
    }
}

/// Rows of `auth ca status` for `target`: every profile on that server, or
/// every profile when `target` is `None`. Divergent pins are reported per
/// row, never as an error.
pub(crate) fn ca_status_rows(config: &Config, target: Option<&str>) -> Result<CaStatusOutput> {
    let mut rows = Vec::new();
    for (name, entry) in &config.profiles {
        if let Some(server) = target
            && entry.server != server
        {
            continue;
        }
        let (state, fingerprint) = match &entry.ca_pem {
            None => (CaPinState::SystemRoots, None),
            Some(pem) => (
                CaPinState::Pinned,
                Some(pem_fingerprint(pem).attach(format!(
                    "stored CA PEM for profile '{name}' is unparseable; run 'uptrakit auth ca trust --server {}' to re-establish",
                    entry.server
                ))?),
            ),
        };
        rows.push(CaStatusRow {
            name: name.clone(),
            server: entry.server.clone(),
            state,
            fingerprint,
        });
    }
    Ok(CaStatusOutput {
        rows,
        target: target.map(str::to_string),
    })
}

/// Full `auth ca status` run: load the target, write its notices to `err`
/// at once, then write the report to `out`.
pub async fn run_ca_status<O: std::io::Write, E: std::io::Write>(
    dirs: &AppDirs,
    server_raw: Option<&str>,
    profile_raw: Option<&str>,
    origins: GlobalOrigins,
    format: crate::output::OutputFormat,
    out: &mut O,
    err: &mut E,
) -> Result<()> {
    let (config, target) = load_ca_target(dirs, server_raw, profile_raw, origins).await?;
    crate::output::emit_notices(&target.notices, err)?;
    let output = ca_status_rows(&config, target.server.as_deref())?;
    crate::output::write_output(format, &output, out)?;
    Ok(())
}

/// Pre-lock half of `auth ca forget`: validate the target and that `config`
/// holds something to forget there. Returns the server.
pub(crate) fn stage_ca_forget(config: &Config, target: Option<String>) -> Result<String> {
    let server = target.ok_or_else(|| report!(CliError::NoCaForgetTarget))?;
    let any = config
        .profiles
        .values()
        .any(|p| p.server == server && crate::store::holds_forgettable_trust(p));
    if !any {
        bail!(CliError::Store(crate::store::StoreError::NothingToForget {
            server
        }));
    }
    Ok(server)
}

/// Locked half of `auth ca forget`: clear or delete every match and return
/// the success line (built after the write).
pub(crate) async fn commit_ca_forget(dirs: &AppDirs, server: String) -> Result<Vec<String>> {
    let outcome = crate::store::forget_server_trust(dirs, server.clone()).await?;
    let list = |names: &[ProfileName]| {
        if names.is_empty() {
            "none".to_string()
        } else {
            names
                .iter()
                .map(ProfileName::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    Ok(vec![format!(
        "Stored CA trust removed for {server} (cleared: {}; pin-only entries deleted: {}). \
         System roots will be used for future connections to it.",
        list(&outcome.cleared),
        list(&outcome.deleted)
    )])
}

/// Full `auth ca forget` run: notices and the success line go to `err`;
/// stdout stays empty.
pub async fn run_ca_forget<E: std::io::Write>(
    dirs: &AppDirs,
    server_raw: Option<&str>,
    profile_raw: Option<&str>,
    origins: GlobalOrigins,
    err: &mut E,
) -> Result<()> {
    let (config, target) = load_ca_target(dirs, server_raw, profile_raw, origins).await?;
    crate::output::emit_notices(&target.notices, err)?;
    let server = stage_ca_forget(&config, target.server)?;
    let lines = commit_ca_forget(dirs, server).await?;
    crate::output::emit_notices(&lines, err)?;
    Ok(())
}

/// Print `msg` to stderr and read one trimmed line from stdin.
pub(crate) fn prompt(msg: &str) -> Result<String> {
    eprint!("{}", msg);
    let mut input = String::new();
    std::io::stdin().read_line(&mut input).context_to()?;
    Ok(input.trim().to_string())
}

fn chrono_date() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}",
        now.year(),
        now.month() as u8,
        now.day()
    )
}

/// Six lowercase hex characters distinguishing one login attempt's
/// `client_name` from any other created the same day on the same host, so a
/// token orphaned by a failed or retried attempt is never confused with a
/// different attempt's live token in `auth token list`.
fn client_name_suffix() -> String {
    Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(6)
        .collect()
}

/// Which post-grant orphan-token recovery form applies.
///
/// `poll_for_token` succeeding means a live, non-expiring `api_tokens` row
/// now exists Controller-side under `client_name`, no matter what happens
/// next in `login()`. Recovery is keyed on *identity*, not just server,
/// because Controller token endpoints are per-user: a same-server profile
/// for a different identity can neither see nor revoke this orphan.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OrphanForm {
    /// A full (email-bearing) profile matching both the normalized server
    /// and the just-authenticated identity still resolves — the remedy can
    /// name it directly.
    Immediate { profile_name: ProfileName },
    /// No such profile resolves (identity unknown, e.g. a failed `/auth/me`;
    /// or the identity is known but no full same-server same-identity
    /// profile survives, including when a same-server profile for a
    /// *different* identity does) — the remedy defers to the next
    /// successful login.
    Deferred,
}

/// Computes which orphan-recovery form applies once identity is known (the
/// `write_login_result` abort point): a full same-server same-identity
/// profile against the pre-grant `config` snapshot resolves to `Immediate`;
/// anything else — no match, or a same-server profile for a *different*
/// identity — falls back to `Deferred`, since [`find_identity_at_server`] is
/// keyed on identity, not just server.
fn compute_orphan_form(config: &Config, server: &str, canonical_email: &str) -> OrphanForm {
    match find_identity_at_server(config, server, canonical_email) {
        Some(profile_name) => OrphanForm::Immediate { profile_name },
        None => OrphanForm::Deferred,
    }
}

/// Builds the orphan-token warning lines for one post-grant abort.
///
/// Pure — no I/O — so the full form x origin matrix is unit-testable
/// without capturing stderr from a real process. The caller `eprintln!`s
/// each returned line in order.
fn orphan_token_warning_lines(
    client_name: &str,
    form: &OrphanForm,
    origins: GlobalOrigins,
) -> Vec<String> {
    let mut lines = vec![format!(
        "Warning: login did not complete, but an API token named `{client_name}` was already \
         granted on the Controller and is now orphaned there."
    )];

    match form {
        OrphanForm::Immediate { profile_name } => {
            if origins.server == ArgOrigin::Env {
                lines.push("  unset UPTRAKIT_SERVER".to_string());
            }
            if origins.token == ArgOrigin::Env {
                lines.push("  unset UPTRAKIT_TOKEN".to_string());
            }
            lines.push(format!(
                "  To revoke it, run `uptrakit auth token list --profile {profile_name}`, find \
                 the entry named `{client_name}`, and `uptrakit auth token revoke <id> \
                 --profile {profile_name}`."
            ));
        }
        OrphanForm::Deferred => {
            if origins.server == ArgOrigin::Env {
                lines.push("  unset UPTRAKIT_SERVER".to_string());
            }
            if origins.token == ArgOrigin::Env {
                lines.push("  unset UPTRAKIT_TOKEN".to_string());
            }
            if origins.profile == ArgOrigin::Env {
                lines.push("  unset UPTRAKIT_PROFILE".to_string());
            }
            lines.push(format!(
                "  After your next successful login to this Controller, run `uptrakit auth \
                 token list`, find the entry named `{client_name}`, and `uptrakit auth token \
                 revoke <id>`."
            ));
        }
    }

    lines
}

/// Validate that a URL uses a safe scheme before opening in a browser.
///
/// Only `https://` URLs are allowed by default. When `allow_http` is true,
/// `http://` URLs are also accepted (for `--insecure` mode).
/// Returns an error for any other scheme (e.g. `file://`, `javascript:`).
fn validate_url_scheme(url: &str, allow_http: bool) -> Result<()> {
    if url.starts_with("https://") {
        return Ok(());
    }
    if allow_http && url.starts_with("http://") {
        return Ok(());
    }
    bail!(CliError::Other(format!(
        "refusing to open URL with untrusted scheme: {url}"
    )))
}

/// Open a URL in the user's default browser.
fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    std::process::Command::new("open").arg(url).spawn()?;
    #[cfg(target_os = "linux")]
    std::process::Command::new("xdg-open").arg(url).spawn()?;
    #[cfg(target_os = "windows")]
    std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn()?;
    // On unsupported targets the supported-target Ok(()) is compiled away, and vice versa,
    // so neither branch sees unreachable_code under warnings=deny.
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    return Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "opening browser not supported on this platform",
    ));
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    Ok(())
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "test assertions — assert!(result.is_ok/is_err()) is idiomatic in tests"
    )]

    use super::*;

    #[test]
    fn auth_status_output_serialization() {
        let user_id = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").expect("uuid");
        let output = AuthStatusOutput {
            server: "https://example.com".to_string(),
            first_name: "John".to_string(),
            last_name: "Doe".to_string(),
            email: "john@example.com".to_string(),
            user_id,
            actions: vec!["settings:read".to_string(), "agents:manage".to_string()],
            authority: "ok".to_string(),
            ca_fingerprint: None,
        };
        let json = serde_json::to_string(&output).expect("serialize");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse");
        assert_eq!(parsed["server"], "https://example.com");
        assert_eq!(parsed["first_name"], "John");
        assert_eq!(parsed["user_id"], user_id.to_string());
        assert_eq!(parsed["actions"][0], "settings:read");
        assert_eq!(parsed["authority"], "ok");
    }

    #[test]
    fn auth_status_human_output() {
        let output = AuthStatusOutput {
            server: "https://example.com".to_string(),
            first_name: "John".to_string(),
            last_name: "Doe".to_string(),
            email: "john@example.com".to_string(),
            user_id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").expect("uuid"),
            actions: vec!["settings:read".to_string()],
            authority: "ok".to_string(),
            ca_fingerprint: None,
        };
        let s = output.to_human_string();
        assert!(s.contains("https://example.com"), "server missing");
        assert!(s.contains("john@example.com"), "email missing");
        assert!(s.contains("settings:read"), "actions missing");
    }

    #[test]
    fn auth_status_output_includes_ca_fingerprint() {
        let fp = "e".repeat(64);
        let output = AuthStatusOutput {
            server: "https://example.com".into(),
            first_name: "Alice".into(),
            last_name: "B".into(),
            email: "alice@b.com".into(),
            user_id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").expect("uuid"),
            actions: vec![],
            authority: "ok".to_string(),
            ca_fingerprint: Some(fp.clone()),
        };
        let json = serde_json::to_string(&output).expect("serialize");
        let v: serde_json::Value = serde_json::from_str(&json).expect("parse");
        assert_eq!(v["ca_fingerprint"], fp);
    }

    #[test]
    fn auth_status_output_null_when_no_ca() {
        let output = AuthStatusOutput {
            server: "https://example.com".into(),
            first_name: "Alice".into(),
            last_name: "B".into(),
            email: "alice@b.com".into(),
            user_id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").expect("uuid"),
            actions: vec![],
            authority: "ok".to_string(),
            ca_fingerprint: None,
        };
        let json = serde_json::to_string(&output).expect("serialize");
        let v: serde_json::Value = serde_json::from_str(&json).expect("parse");
        assert_eq!(v["ca_fingerprint"], serde_json::Value::Null);
    }

    #[test]
    fn auth_status_human_output_shows_ca_trust() {
        let fp = "e".repeat(64);
        let output = AuthStatusOutput {
            server: "https://example.com".into(),
            first_name: "A".into(),
            last_name: "B".into(),
            email: "a@b.com".into(),
            user_id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").expect("uuid"),
            actions: vec![],
            authority: "ok".to_string(),
            ca_fingerprint: Some(fp.clone()),
        };
        let s = output.to_human_string();
        assert!(s.contains(&fp), "fingerprint missing from human output");
    }

    #[test]
    fn auth_status_human_output_shows_system_roots_when_no_ca() {
        let output = AuthStatusOutput {
            server: "https://example.com".into(),
            first_name: "A".into(),
            last_name: "B".into(),
            email: "a@b.com".into(),
            user_id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").expect("uuid"),
            actions: vec![],
            authority: "ok".to_string(),
            ca_fingerprint: None,
        };
        let s = output.to_human_string();
        assert!(s.contains("system roots"), "system roots line missing");
    }

    #[test]
    fn auth_status_human_output_shows_unavailable_authority_note() {
        // Routes through `authority_to_string` (the same conversion `status()`
        // calls) rather than a hand-written "unavailable" literal, so this test
        // fails if the producer's mapping and the `to_human_string()` note
        // trigger (`AUTHORITY_UNAVAILABLE`) ever drift apart.
        let output = AuthStatusOutput {
            server: "https://example.com".into(),
            first_name: "A".into(),
            last_name: "B".into(),
            email: "a@b.com".into(),
            user_id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").expect("uuid"),
            actions: vec![],
            authority: authority_to_string(AuthorityStatus::Unavailable).to_string(),
            ca_fingerprint: None,
        };
        let s = output.to_human_string();
        assert!(
            s.contains("Authority:   unavailable"),
            "unavailable authority note missing"
        );
    }

    #[test]
    fn authority_to_string_matches_the_note_trigger_constants() {
        // Direct pin on the shared mapping: if either variant's string tag
        // changes without updating `AUTHORITY_OK`/`AUTHORITY_UNAVAILABLE`
        // together, this fails loudly instead of silently suppressing the
        // degraded-authority note.
        assert_eq!(authority_to_string(AuthorityStatus::Ok), AUTHORITY_OK);
        assert_eq!(
            authority_to_string(AuthorityStatus::Unavailable),
            AUTHORITY_UNAVAILABLE
        );
    }

    #[test]
    fn auth_status_human_output_omits_unavailable_note_when_ok() {
        let output = AuthStatusOutput {
            server: "https://example.com".into(),
            first_name: "A".into(),
            last_name: "B".into(),
            email: "a@b.com".into(),
            user_id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").expect("uuid"),
            actions: vec!["settings:read".to_string()],
            authority: authority_to_string(AuthorityStatus::Ok).to_string(),
            ca_fingerprint: None,
        };
        let s = output.to_human_string();
        assert!(
            !s.contains("Authority:"),
            "unavailable authority note should not render when authority is ok"
        );
    }

    #[test]
    fn token_create_output_serialization() {
        let id = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440001").expect("uuid");
        let output = TokenCreateOutput {
            id,
            token: "secret-value".to_string(),
        };
        let json = serde_json::to_string(&output).expect("serialize");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse");
        assert_eq!(parsed["id"], id.to_string());
        assert_eq!(parsed["token"], "secret-value");
    }

    #[test]
    fn token_create_human_output() {
        let output = TokenCreateOutput {
            id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440001").expect("uuid"),
            token: "secret-value".to_string(),
        };
        let s = output.to_human_string();
        assert!(s.contains("Token created"), "header missing");
        assert!(s.contains("secret-value"), "token missing");
        assert!(s.contains("securely"), "security note missing");
    }

    #[test]
    fn token_list_output_serialization() {
        use time::macros::datetime;
        let id1 = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440001").expect("uuid");
        let id2 = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440002").expect("uuid");
        let output = TokenListOutput {
            tokens: vec![
                TokenEntry {
                    id: id1,
                    name: "my-token".to_string(),
                    created_at: datetime!(2025-01-01 00:00:00 UTC),
                    status: TokenStatus::Active,
                },
                TokenEntry {
                    id: id2,
                    name: "old-token".to_string(),
                    created_at: datetime!(2024-06-15 12:00:00 UTC),
                    status: TokenStatus::Revoked,
                },
            ],
        };
        let json = serde_json::to_string(&output).expect("serialize");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse");
        assert_eq!(parsed["tokens"].as_array().expect("array").len(), 2);
        assert_eq!(parsed["tokens"][0]["status"], "active");
        assert_eq!(parsed["tokens"][1]["status"], "revoked");
    }

    #[test]
    fn token_list_empty_human_output() {
        let output = TokenListOutput { tokens: vec![] };
        assert!(output.to_human_string().contains("No API tokens"));
    }

    #[test]
    fn token_list_human_output_has_header() {
        use time::macros::datetime;
        let output = TokenListOutput {
            tokens: vec![TokenEntry {
                id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440001").expect("uuid"),
                name: "my-token".to_string(),
                created_at: datetime!(2025-01-01 00:00:00 UTC),
                status: TokenStatus::Active,
            }],
        };
        let s = output.to_human_string();
        assert!(s.contains("my-token"), "name missing");
        assert!(s.contains("active"), "status missing");
    }

    #[test]
    fn token_revoke_human_output() {
        let id = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440001").expect("uuid");
        let output = TokenRevokeOutput { id, revoked: true };
        let s = output.to_human_string();
        assert!(s.contains("revoked"), "revoked word missing");
        assert!(
            s.contains("550e8400-e29b-41d4-a716-446655440001"),
            "id missing"
        );
    }

    #[test]
    fn token_status_display() {
        assert_eq!(TokenStatus::Active.to_string(), "active");
        assert_eq!(TokenStatus::Revoked.to_string(), "revoked");
    }

    #[test]
    fn token_status_serialization() {
        let json = serde_json::to_string(&TokenStatus::Active).expect("serialize");
        assert_eq!(json, r#""active""#);
        let json = serde_json::to_string(&TokenStatus::Revoked).expect("serialize");
        assert_eq!(json, r#""revoked""#);
    }

    #[test]
    fn chrono_date_format_is_yyyy_mm_dd() {
        let date = chrono_date();
        // Must match YYYY-MM-DD pattern
        assert_eq!(date.len(), 10, "date should be 10 characters: {date}");
        let parts: Vec<&str> = date.split('-').collect();
        assert_eq!(parts.len(), 3, "date should have 3 dash-separated parts");
        assert_eq!(parts[0].len(), 4, "year should be 4 digits");
        assert_eq!(parts[1].len(), 2, "month should be 2 digits");
        assert_eq!(parts[2].len(), 2, "day should be 2 digits");
        // All parts should be numeric
        assert!(parts[0].chars().all(|c| c.is_ascii_digit()));
        assert!(parts[1].chars().all(|c| c.is_ascii_digit()));
        assert!(parts[2].chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn validate_url_scheme_https_allowed() {
        assert!(validate_url_scheme("https://example.com/auth", false).is_ok());
        assert!(validate_url_scheme("https://example.com/auth", true).is_ok());
    }

    #[test]
    fn validate_url_scheme_http_requires_insecure() {
        assert!(validate_url_scheme("http://example.com/auth", false).is_err());
        assert!(validate_url_scheme("http://example.com/auth", true).is_ok());
    }

    #[test]
    fn validate_url_scheme_rejects_dangerous_schemes() {
        assert!(validate_url_scheme("file:///etc/passwd", false).is_err());
        assert!(validate_url_scheme("file:///etc/passwd", true).is_err());
        assert!(validate_url_scheme("javascript:alert(1)", false).is_err());
        assert!(validate_url_scheme("ftp://example.com", false).is_err());
        assert!(validate_url_scheme("data:text/html,<h1>hi</h1>", false).is_err());
    }

    #[test]
    fn validate_url_scheme_rejects_empty_and_relative() {
        assert!(validate_url_scheme("", false).is_err());
        assert!(validate_url_scheme("/path/only", false).is_err());
        assert!(validate_url_scheme("example.com", false).is_err());
    }

    #[test]
    fn token_revoke_output_serialization() {
        let id = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440001").expect("uuid");
        let output = TokenRevokeOutput { id, revoked: true };
        let json = serde_json::to_string(&output).expect("serialize");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse");
        assert_eq!(parsed["id"], id.to_string());
        assert_eq!(parsed["revoked"], true);
    }

    mod fingerprint_tests {
        use super::*;

        #[test]
        fn plain_hex_accepted() {
            let fp = "a".repeat(64);
            assert_eq!(parse_fingerprint(&fp).unwrap(), fp);
        }

        #[test]
        fn sha256_prefix_stripped() {
            let hex = "b".repeat(64);
            let input = format!("sha256:{hex}");
            assert_eq!(parse_fingerprint(&input).unwrap(), hex);
        }

        #[test]
        fn unsupported_prefix_rejected() {
            let err = parse_fingerprint("sha1:aabbcc").unwrap_err();
            assert!(
                err.to_string()
                    .contains("unsupported fingerprint algorithm 'sha1'")
            );
        }

        #[test]
        fn wrong_length_rejected() {
            let err = parse_fingerprint("aabbcc").unwrap_err();
            assert!(err.to_string().contains("64 lowercase hex characters"));
        }

        #[test]
        fn uppercase_hex_rejected() {
            let fp = "A".repeat(64);
            let err = parse_fingerprint(&fp).unwrap_err();
            assert!(err.to_string().contains("64 lowercase hex characters"));
        }

        #[test]
        fn non_hex_chars_rejected() {
            let fp = format!("{}zzzz", "a".repeat(60));
            let err = parse_fingerprint(&fp).unwrap_err();
            assert!(err.to_string().contains("64 lowercase hex characters"));
        }

        #[test]
        fn exactly_64_lowercase_hex_passes() {
            let fp = "0123456789abcdef".repeat(4);
            assert_eq!(fp.len(), 64);
            assert_eq!(parse_fingerprint(&fp).unwrap(), fp);
        }
    }
}

#[cfg(test)]
mod ca_trust_tests {
    use super::*;
    use httpmock::prelude::*;

    // `establish_ca_trust` now operates purely on an in-memory `ProfileConfig`
    // (no filesystem/`AppDirs` interaction inside it), so these tests need no
    // temp-HOME scaffolding at all.

    fn make_test_cert_pem() -> String {
        let key_pair =
            rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("key pair");
        let params = rcgen::CertificateParams::default();
        params
            .self_signed(&key_pair)
            .expect("self-signed cert")
            .pem()
    }

    fn fingerprint_of_pem(pem: &str) -> String {
        super::pem_fingerprint(pem).expect("parse pem")
    }

    #[tokio::test]
    async fn fetch_succeeds_with_matching_fingerprint_hint() {
        let pem = make_test_cert_pem();
        let fp = fingerprint_of_pem(&pem);

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(pem.as_str());
        });

        let returned = establish_ca_trust(&server.base_url(), Some(&fp), false, None)
            .await
            .expect("should succeed");
        assert_eq!(returned, pem);
    }

    #[tokio::test]
    async fn fetch_fails_with_wrong_fingerprint_hint() {
        let pem = make_test_cert_pem();
        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(pem.as_str());
        });

        let wrong_fp = "0".repeat(64);
        let err = establish_ca_trust(&server.base_url(), Some(&wrong_fp), false, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("CA fingerprint mismatch"));
    }

    #[tokio::test]
    async fn non_interactive_without_fingerprint_fails() {
        let pem = make_test_cert_pem();
        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(pem.as_str());
        });

        let err = establish_ca_trust(&server.base_url(), None, false, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("non-interactive"));
    }

    #[test]
    fn declined_confirmation_returns_the_abort_error_and_no_pem() {
        for answer in ["n", ""] {
            let err = accept_confirmed_ca(answer, "PEM-NEW".to_string())
                .expect_err("only y and yes accept the CA");
            assert!(
                matches!(
                    err.current_context(),
                    CliError::Other(msg) if msg == "CA trust establishment aborted by user"
                ),
                "answer {answer:?}: {err}"
            );
        }
    }

    #[test]
    fn accepted_confirmation_returns_the_fetched_pem() {
        for answer in ["y", "yes", "Y", "YES"] {
            let pem = accept_confirmed_ca(answer, "PEM-NEW".to_string())
                .expect("y and yes accept the CA in any letter case");
            assert_eq!(pem, "PEM-NEW", "answer {answer:?}");
        }
    }

    #[tokio::test]
    async fn stored_ca_matches_fetched_proceeds_silently() {
        let pem = make_test_cert_pem();
        let fp = fingerprint_of_pem(&pem);

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(pem.as_str());
        });

        let returned = establish_ca_trust(&server.base_url(), Some(&fp), false, Some(&pem))
            .await
            .expect("should succeed — fingerprints match");
        assert_eq!(returned, pem);
    }

    #[tokio::test]
    async fn stored_ca_matches_fetched_still_checks_fingerprint_hint() {
        let pem = make_test_cert_pem();

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(pem.as_str());
        });

        let wrong_fp = "0".repeat(64);
        let err = establish_ca_trust(&server.base_url(), Some(&wrong_fp), false, Some(&pem))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("CA fingerprint mismatch"), "{msg}");
    }

    #[tokio::test]
    async fn stored_ca_differs_allow_rotation_false_fails() {
        let pem = make_test_cert_pem();
        let old_fp = fingerprint_of_pem(&pem);
        let new_pem = make_test_cert_pem();
        let new_fp = fingerprint_of_pem(&new_pem);

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(new_pem.as_str());
        });

        let err = establish_ca_trust(&server.base_url(), Some(&new_fp), false, Some(&pem))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Controller CA has changed"), "{msg}");
        assert!(
            msg.contains(&format!("stored: {old_fp}, fetched: {new_fp}")),
            "{msg}"
        );
        assert!(
            msg.contains(&format!(
                "Run 'uptrakit auth ca trust --server {} --tofu={new_fp}' to update.",
                server.base_url()
            )),
            "{msg}"
        );
    }

    #[tokio::test]
    async fn stored_ca_differs_allow_rotation_true_updates() {
        let pem = make_test_cert_pem();
        let new_pem = make_test_cert_pem();
        let new_fp = fingerprint_of_pem(&new_pem);

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(new_pem.as_str());
        });

        let returned = establish_ca_trust(&server.base_url(), Some(&new_fp), true, Some(&pem))
            .await
            .expect("should succeed — rotation allowed");
        assert_eq!(returned, new_pem);
    }

    #[tokio::test]
    async fn stored_ca_differs_allow_rotation_true_still_checks_fingerprint() {
        let pem = make_test_cert_pem();
        let new_pem = make_test_cert_pem();

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(new_pem.as_str());
        });

        let wrong_fp = "0".repeat(64);
        let err = establish_ca_trust(&server.base_url(), Some(&wrong_fp), true, Some(&pem))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("CA fingerprint mismatch"));
    }

    #[tokio::test]
    async fn damaged_stored_pin_allow_rotation_true_replaces_it() {
        let new_pem = make_test_cert_pem();
        let new_fp = fingerprint_of_pem(&new_pem);

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(new_pem.as_str());
        });

        let returned = establish_ca_trust(&server.base_url(), Some(&new_fp), true, Some("garbage"))
            .await
            .expect("should succeed: a damaged pin may be replaced");
        assert_eq!(returned, new_pem);
    }

    #[tokio::test]
    async fn damaged_stored_pin_allow_rotation_true_still_checks_fingerprint() {
        let new_pem = make_test_cert_pem();

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(new_pem.as_str());
        });

        let wrong_fp = "0".repeat(64);
        let err = establish_ca_trust(&server.base_url(), Some(&wrong_fp), true, Some("garbage"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("CA fingerprint mismatch"));
    }

    #[tokio::test]
    async fn damaged_stored_pin_allow_rotation_false_fails_to_parse() {
        let new_pem = make_test_cert_pem();
        let new_fp = fingerprint_of_pem(&new_pem);

        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(new_pem.as_str());
        });

        let err = establish_ca_trust(&server.base_url(), Some(&new_fp), false, Some("garbage"))
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("failed to parse CA certificate PEM")
        );
    }

    #[tokio::test]
    async fn non_200_response_returns_clear_error() {
        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(reqwest::StatusCode::NOT_FOUND.as_u16())
                .body("Not Found");
        });

        let err = establish_ca_trust(&server.base_url(), Some(&"a".repeat(64)), false, None)
            .await
            .unwrap_err();
        // Should get HTTP error, not "failed to parse CA certificate PEM"
        let msg = err.to_string();
        assert!(
            !msg.contains("failed to parse"),
            "got misleading parse error: {msg}"
        );
        assert!(
            msg.contains(&reqwest::StatusCode::NOT_FOUND.to_string()),
            "error does not name the HTTP failure: {msg}"
        );
        assert!(
            !msg.contains("CA fingerprint mismatch"),
            "fetch failure was swallowed: {msg}"
        );
    }
}

#[cfg(test)]
mod status_and_token_seam_tests {
    use super::*;
    use crate::profile::ArgOrigin;
    use crate::store::save_credentials;
    use httpmock::prelude::*;

    fn temp_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve AppDirs");
        (config_dir, state_dir, dirs)
    }

    fn no_origins() -> GlobalOrigins {
        GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Absent,
        }
    }

    fn make_test_cert_pem() -> String {
        let key_pair =
            rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("key pair");
        let params = rcgen::CertificateParams::default();
        params
            .self_signed(&key_pair)
            .expect("self-signed cert")
            .pem()
    }

    /// Seed a profile in the store, optionally pinned, with a stored
    /// credential token, and optionally as the store's default profile.
    async fn seed_profile(
        dirs: &AppDirs,
        name: &str,
        server: &str,
        token: &str,
        ca_pem: Option<String>,
        as_default: bool,
    ) {
        let profile_name: ProfileName = name.parse().expect("valid name");

        let mut config = load_config(dirs).await.unwrap_or_default();
        config.profiles.insert(
            profile_name.clone(),
            ProfileConfig::new(
                server.to_string(),
                Some(format!("{name}@example.com")),
                ca_pem,
            ),
        );
        if as_default {
            config.default_profile = Some(profile_name.clone());
        }
        save_config(dirs, &config).await.expect("save config");

        let mut creds = load_credentials(dirs).await.unwrap_or_default();
        creds.tokens.insert(
            profile_name,
            ProfileCredential::new(SecretString::new(token)),
        );
        save_credentials(dirs, &creds)
            .await
            .expect("save credentials");
    }

    fn mock_auth_me(server: &MockServer, email: &str) {
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/auth/me");
            then.status(200).json_body(serde_json::json!({
                "id": "550e8400-e29b-41d4-a716-446655440000",
                "email": email,
                "first_name": "Test",
                "last_name": "User",
                "actions": ["settings:read"],
                "authority": "ok",
                "has_pending_email_change": false,
            }));
        });
    }

    #[tokio::test]
    async fn status_default_profile_reports_its_own_pin() {
        let (_cfg, _state, dirs) = temp_dirs();
        let pem = make_test_cert_pem();
        let fp = super::pem_fingerprint(&pem).expect("fingerprint");

        let server = MockServer::start_async().await;
        mock_auth_me(&server, "default@example.com");

        seed_profile(
            &dirs,
            "default",
            &server.base_url(),
            "tok-default",
            Some(pem),
            true,
        )
        .await;

        let output = status(&dirs, None, None, None, no_origins(), false, None)
            .await
            .expect("status should succeed");

        assert_eq!(output.server, server.base_url());
        assert_eq!(output.email, "default@example.com");
        assert_eq!(output.ca_fingerprint.as_deref(), Some(fp.as_str()));
    }

    /// The HTTP client accepts a pin without any certificate block, so the
    /// fingerprint step is the one that reports it.
    #[tokio::test]
    async fn status_unreadable_pin_fails_naming_the_server_in_the_remedy() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = MockServer::start_async().await;
        mock_auth_me(&server, "default@example.com");
        seed_profile(
            &dirs,
            "default",
            &server.base_url(),
            "tok-default",
            Some(String::new()),
            true,
        )
        .await;

        let err = status(&dirs, None, None, None, no_origins(), false, None)
            .await
            .expect_err("an unreadable pin has no fingerprint");
        let remedy = format!(
            "run 'uptrakit auth ca trust --server {}' to re-establish",
            server.base_url()
        );
        assert!(err.to_string().contains(&remedy), "{err}");
    }

    #[tokio::test]
    async fn status_named_profile_reports_that_profiles_own_pin_not_defaults() {
        let (_cfg, _state, dirs) = temp_dirs();
        let pem_default = make_test_cert_pem();
        let pem_x = make_test_cert_pem();
        let fp_x = super::pem_fingerprint(&pem_x).expect("fingerprint");

        let server = MockServer::start_async().await;
        mock_auth_me(&server, "x@example.com");

        // Default profile A: pinned with a DIFFERENT pin than X so the
        // assertion below can distinguish which pin was actually reported.
        seed_profile(
            &dirs,
            "a",
            &server.base_url(),
            "tok-a",
            Some(pem_default),
            true,
        )
        .await;
        seed_profile(&dirs, "x", &server.base_url(), "tok-x", Some(pem_x), false).await;

        let origins = GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Flag,
        };
        let output = status(&dirs, None, None, Some("x"), origins, false, None)
            .await
            .expect("status should succeed");

        assert_eq!(
            output.ca_fingerprint.as_deref(),
            Some(fp_x.as_str()),
            "must report X's own pin, not the default profile's"
        );
    }

    #[tokio::test]
    async fn status_unpinned_selected_profile_falls_back_to_server_scoped_pin() {
        let (_cfg, _state, dirs) = temp_dirs();
        let pem_y = make_test_cert_pem();
        let fp_y = super::pem_fingerprint(&pem_y).expect("fingerprint");

        let server = MockServer::start_async().await;
        mock_auth_me(&server, "x@example.com");

        // X is unpinned; sibling Y on the same server carries the pin that
        // the resolver's server-scoped fallback must surface.
        seed_profile(&dirs, "x", &server.base_url(), "tok-x", None, false).await;
        seed_profile(&dirs, "y", &server.base_url(), "tok-y", Some(pem_y), false).await;

        let origins = GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Flag,
        };
        let output = status(&dirs, None, None, Some("x"), origins, false, None)
            .await
            .expect("status should succeed");

        assert_eq!(
            output.ca_fingerprint.as_deref(),
            Some(fp_y.as_str()),
            "must fall back to the server-scoped sibling pin, never None"
        );
    }

    #[tokio::test]
    async fn status_server_override_conflicts_with_selected_profile() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = MockServer::start_async().await;

        seed_profile(&dirs, "default", &server.base_url(), "tok", None, true).await;

        let origins = GlobalOrigins {
            server: ArgOrigin::Flag,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Absent,
        };
        let err = status(
            &dirs,
            Some("https://other.example.com"),
            None,
            None,
            origins,
            false,
            None,
        )
        .await
        .unwrap_err();

        let ctx = err.current_context();
        assert!(
            matches!(ctx, CliError::ProfileServerConflict { .. }),
            "expected ProfileServerConflict, got: {ctx:?}"
        );
        let msg = err.to_string();
        assert!(msg.contains("--server"), "missing --server in: {msg}");
    }

    #[tokio::test]
    async fn token_list_routes_through_the_named_profiles_token() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/auth/api-tokens")
                .header("Authorization", "Bearer tok-p");
            then.status(200)
                .json_body(serde_json::json!({ "tokens": [] }));
        });

        seed_profile(&dirs, "p", &server.base_url(), "tok-p", None, false).await;

        let origins = GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Flag,
        };
        let output = token_list(&dirs, None, None, Some("p"), origins, false, None)
            .await
            .expect("token_list should succeed via the named profile's token");

        assert!(output.tokens.is_empty());
    }
}

#[cfg(test)]
mod login_seeding_tests {
    use super::*;
    use crate::store::save_credentials;
    use httpmock::prelude::*;

    fn temp_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve AppDirs");
        (config_dir, state_dir, dirs)
    }

    fn origins(server: ArgOrigin, profile: ArgOrigin) -> GlobalOrigins {
        GlobalOrigins {
            server,
            token: ArgOrigin::Absent,
            profile,
        }
    }

    fn full_profile(server: &str) -> ProfileConfig {
        ProfileConfig::new(server.to_string(), Some("a@example.com".to_string()), None)
    }

    fn pin_only_profile(server: &str) -> ProfileConfig {
        ProfileConfig::new(server.to_string(), None, None)
    }

    fn name(s: &str) -> ProfileName {
        s.parse().expect("valid profile name")
    }

    // -- determine_login_seed --------------------------------------------

    #[test]
    fn seed_empty_store_bare_login_discovers() {
        let config = Config::default();
        assert!(matches!(
            determine_login_seed(&config, None),
            LoginSeed::NoSeedDiscover
        ));
    }

    #[test]
    fn seed_default_profile_seeds_its_server() {
        let mut config = Config::default();
        config
            .profiles
            .insert(name("d"), full_profile("https://d.example.com"));
        config.default_profile = Some(name("d"));

        match determine_login_seed(&config, None) {
            LoginSeed::Seeded(server) => assert_eq!(server, "https://d.example.com"),
            other => panic!("expected Seeded, got a different variant: {other:?}"),
        }
    }

    #[test]
    fn seed_no_default_sole_entry_seeds() {
        let mut config = Config::default();
        config
            .profiles
            .insert(name("only"), full_profile("https://only.example.com"));

        match determine_login_seed(&config, None) {
            LoginSeed::Seeded(server) => assert_eq!(server, "https://only.example.com"),
            other => panic!("expected Seeded, got a different variant: {other:?}"),
        }
    }

    #[test]
    fn seed_no_default_several_entries_discovers() {
        let mut config = Config::default();
        config
            .profiles
            .insert(name("a"), full_profile("https://a.example.com"));
        config
            .profiles
            .insert(name("b"), full_profile("https://b.example.com"));

        assert!(matches!(
            determine_login_seed(&config, None),
            LoginSeed::NoSeedDiscover
        ));
    }

    #[test]
    fn seed_explicit_target_names_existing_profile_seeds_its_server() {
        let mut config = Config::default();
        config
            .profiles
            .insert(name("prod"), full_profile("https://prod.example.com"));

        match determine_login_seed(&config, Some(&name("prod"))) {
            LoginSeed::Seeded(server) => assert_eq!(server, "https://prod.example.com"),
            other => panic!("expected Seeded, got a different variant: {other:?}"),
        }
    }

    #[test]
    fn seed_explicit_nonexistent_target_in_full_profile_store_is_collision_trap() {
        let mut config = Config::default();
        config
            .profiles
            .insert(name("a"), full_profile("https://a.example.com"));

        assert!(matches!(
            determine_login_seed(&config, Some(&name("nope"))),
            LoginSeed::NoSeedManual
        ));
    }

    #[test]
    fn seed_explicit_nonexistent_target_in_all_pin_only_store_behaves_like_bare_login() {
        let mut config = Config::default();
        config
            .profiles
            .insert(name("pin"), pin_only_profile("https://pin.example.com"));

        // Sole entry, pin-only, no default: bare-login rule seeds it — the
        // collision trap does NOT apply when the store holds no full profile.
        match determine_login_seed(&config, Some(&name("nope"))) {
            LoginSeed::Seeded(server) => assert_eq!(server, "https://pin.example.com"),
            other => panic!("expected Seeded, got a different variant: {other:?}"),
        }
    }

    // -- compute_login_target ---------------------------------------------

    #[test]
    fn target_flag_selects_named_profile() {
        let target =
            compute_login_target(Some("prod"), origins(ArgOrigin::Absent, ArgOrigin::Flag))
                .expect("valid name");
        assert_eq!(target, Some(name("prod")));
    }

    #[test]
    fn target_env_is_ignored_even_when_well_formed() {
        let target = compute_login_target(Some("prod"), origins(ArgOrigin::Absent, ArgOrigin::Env))
            .expect("env origin never errors");
        assert_eq!(target, None, "UPTRAKIT_PROFILE must be ignored by login");
    }

    #[test]
    fn target_env_malformed_value_is_ignored_not_an_error() {
        // A malformed env-sourced value must be ignored like an unknown
        // source, not surfaced as a parse error, since login() never even
        // attempts to parse it.
        let target = compute_login_target(
            Some("has spaces"),
            origins(ArgOrigin::Absent, ArgOrigin::Env),
        )
        .expect("malformed env value must be ignored, not rejected");
        assert_eq!(target, None);
    }

    #[test]
    fn target_flag_malformed_value_errors() {
        let err = compute_login_target(Some(""), origins(ArgOrigin::Absent, ArgOrigin::Flag))
            .expect_err("empty --profile value must be rejected");
        assert!(err.to_string().contains("--profile"));
    }

    #[test]
    fn target_absent_is_none() {
        let target = compute_login_target(None, origins(ArgOrigin::Absent, ArgOrigin::Absent))
            .expect("absent is never an error");
        assert_eq!(target, None);
    }

    // -- check_login_target_server_match -----------------------------------

    #[test]
    fn preflight_no_target_always_ok() {
        let config = Config::default();
        check_login_target_server_match(
            None,
            &config,
            "https://x.example.com",
            None,
            origins(ArgOrigin::Absent, ArgOrigin::Absent),
        )
        .expect("no target: nothing to check");
    }

    #[test]
    fn preflight_target_not_yet_stored_is_ok() {
        let config = Config::default();
        check_login_target_server_match(
            Some(&name("fresh")),
            &config,
            "https://x.example.com",
            None,
            origins(ArgOrigin::Absent, ArgOrigin::Flag),
        )
        .expect("brand-new target has nothing to conflict with");
    }

    #[test]
    fn preflight_matching_server_proceeds() {
        let mut config = Config::default();
        config
            .profiles
            .insert(name("prod"), full_profile("https://prod.example.com"));

        check_login_target_server_match(
            Some(&name("prod")),
            &config,
            "https://prod.example.com",
            Some("https://prod.example.com"),
            origins(ArgOrigin::Flag, ArgOrigin::Flag),
        )
        .expect("equal --server is redundant but not an error");
    }

    #[test]
    fn preflight_mismatch_from_flag_names_flag_source() {
        let mut config = Config::default();
        config
            .profiles
            .insert(name("prod"), full_profile("https://prod.example.com"));

        let err = check_login_target_server_match(
            Some(&name("prod")),
            &config,
            "https://other.example.com",
            Some("https://other.example.com"),
            origins(ArgOrigin::Flag, ArgOrigin::Flag),
        )
        .expect_err("mismatched --server must abort");
        let msg = err.to_string();
        assert!(
            msg.contains("--server"),
            "missing --server source in: {msg}"
        );
        assert!(msg.contains("prod"));
    }

    #[test]
    fn preflight_mismatch_from_env_names_env_source() {
        let mut config = Config::default();
        config
            .profiles
            .insert(name("prod"), full_profile("https://prod.example.com"));

        let err = check_login_target_server_match(
            Some(&name("prod")),
            &config,
            "https://other.example.com",
            Some("https://other.example.com"),
            origins(ArgOrigin::Env, ArgOrigin::Flag),
        )
        .expect_err("mismatched UPTRAKIT_SERVER must abort");
        assert!(err.to_string().contains("UPTRAKIT_SERVER"));
    }

    #[test]
    fn preflight_mismatch_from_prompt_names_prompt_source() {
        let mut config = Config::default();
        config
            .profiles
            .insert(name("prod"), full_profile("https://prod.example.com"));

        let err = check_login_target_server_match(
            Some(&name("prod")),
            &config,
            "https://other.example.com",
            None,
            origins(ArgOrigin::Absent, ArgOrigin::Flag),
        )
        .expect_err("mismatched prompt entry must abort");
        assert!(err.to_string().contains("entered at the prompt"));
    }

    // -- login() capture-gate + pre-flight wiring (integration) -----------

    #[tokio::test(start_paused = true)]
    async fn login_rejects_invalid_flag_server_before_any_network_io() {
        let (_cfg, _state, dirs) = temp_dirs();
        let origins = origins(ArgOrigin::Flag, ArgOrigin::Absent);

        let err = login(&dirs, Some("not a url"), None, origins, false, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("flag-supplied"));
    }

    #[tokio::test(start_paused = true)]
    async fn login_rejects_invalid_env_server_naming_env_source() {
        let (_cfg, _state, dirs) = temp_dirs();
        let origins = origins(ArgOrigin::Env, ArgOrigin::Absent);

        let err = login(&dirs, Some("ftp://bad-scheme"), None, origins, false, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("environment-variable"));
    }

    #[tokio::test(start_paused = true)]
    async fn login_preflight_mismatch_aborts_before_any_ca_fetch() {
        let (_cfg, _state, dirs) = temp_dirs();

        let stored_server = MockServer::start_async().await;
        seed_profile_for_login(&dirs, "prod", &stored_server.base_url(), "tok-prod").await;

        // A different server than the one "prod" is stored for. Register a
        // CA mock on it so a hit would prove the pre-flight check ran too
        // late; the assertion below proves it never fired.
        let other_server = MockServer::start_async().await;
        let ca_mock = other_server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body("unused");
        });

        let origins = origins(ArgOrigin::Flag, ArgOrigin::Flag);
        let err = login(
            &dirs,
            Some(&other_server.base_url()),
            Some("prod"),
            origins,
            false,
            Some(String::new()),
        )
        .await
        .unwrap_err();

        assert!(err.to_string().contains("prod"));
        ca_mock.assert_calls(0);
    }

    // Not start_paused: a login that drops the pin sends a real request to the
    // MockServer, and the test must see that request.
    #[tokio::test]
    async fn login_applies_a_pin_only_entry_before_the_first_request() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = MockServer::start_async().await;
        let device = server.mock(|when, then| {
            when.method(POST).path("/api/v1/oauth/device_authorization");
            then.status(uptrakit_openapi_client::StatusCode::INTERNAL_SERVER_ERROR.as_u16());
        });
        // A broken pin makes its use visible: the client build fails before any
        // request. A login that drops the pin reaches the Controller instead.
        let mut config = Config::default();
        config.profiles.insert(
            name("pinned"),
            ProfileConfig::new(
                server.base_url(),
                None,
                Some("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".into()),
            ),
        );
        save_config(&dirs, &config).await.expect("save config");

        login(
            &dirs,
            Some(&server.base_url()),
            Some("ci"),
            origins(ArgOrigin::Flag, ArgOrigin::Flag),
            false,
            None,
        )
        .await
        .expect_err("a broken pin must fail the client build");
        device.assert_calls(0);
    }

    /// Put a TLS listener with a certificate from a fresh private CA in front
    /// of `upstream`. Returns the `https` base URL and the PEM of the CA.
    async fn tls_front(upstream: std::net::SocketAddr) -> (String, String) {
        let ca_key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("ca key");
        let mut ca_params = rcgen::CertificateParams::default();
        ca_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Login Test CA");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_pem = ca_params.self_signed(&ca_key).expect("ca cert").pem();
        let issuer = rcgen::Issuer::new(ca_params, ca_key);
        let leaf_key =
            rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("leaf key");
        let leaf = rcgen::CertificateParams::new(vec!["localhost".to_string()])
            .expect("leaf params")
            .signed_by(&leaf_key, &issuer)
            .expect("leaf cert");

        let tls = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into(),
        )
        .expect("server config");
        let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(tls));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let port = listener.local_addr().expect("local addr").port();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    // A client that does not trust the CA aborts the handshake.
                    let Ok(mut client) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let mut server = tokio::net::TcpStream::connect(upstream)
                        .await
                        .expect("connect upstream");
                    // An error here is only a closed connection.
                    drop(tokio::io::copy_bidirectional(&mut client, &mut server).await);
                });
            }
        });
        (format!("https://localhost:{port}"), ca_pem)
    }

    // Not start_paused: this test does real TLS and HTTP round-trips. The
    // device flow waits for its minimum poll interval of one second.
    #[tokio::test]
    async fn login_from_a_pin_only_store_uses_and_stores_the_pin() {
        use uptrakit_openapi_client::StatusCode;

        let (_cfg, _state, dirs) = temp_dirs();
        let upstream = MockServer::start_async().await;
        // The `http` scheme keeps the login from opening a browser.
        let device = upstream.mock(|when, then| {
            when.method(POST).path("/api/v1/oauth/device_authorization");
            then.status(StatusCode::OK).json_body(serde_json::json!({
                "device_code": "dev",
                "user_code": "AAAA-BBBB",
                "verification_uri": "http://localhost/device",
                "verification_uri_complete": "http://localhost/device?user_code=AAAA-BBBB",
                "expires_in": 60,
                "interval": 1,
            }));
        });
        let token = upstream.mock(|when, then| {
            when.method(POST).path("/api/v1/oauth/token");
            then.status(StatusCode::OK)
                .json_body(serde_json::json!({"access_token": "new-tok", "token_type": "Bearer"}));
        });
        let me = upstream.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/auth/me")
                .header("authorization", "Bearer new-tok");
            then.status(StatusCode::OK).json_body(serde_json::json!({
                "id": Uuid::nil(),
                "email": "ci@example.com",
                "first_name": "C",
                "last_name": "I",
                "actions": [],
                "authority": "ok",
                "has_pending_email_change": false,
            }));
        });
        let (server, ca_pem) = tls_front(*upstream.address()).await;
        let mut config = Config::default();
        config.profiles.insert(
            name("localhost"),
            ProfileConfig::new(server.clone(), None, Some(ca_pem.clone())),
        );
        save_config(&dirs, &config).await.expect("save config");

        login(
            &dirs,
            Some(&server),
            Some("ci"),
            origins(ArgOrigin::Flag, ArgOrigin::Flag),
            false,
            None,
        )
        .await
        .expect("each request must trust the stored pin");

        device.assert_calls(1);
        token.assert_calls(1);
        me.assert_calls(1);
        let config = load_config(&dirs).await.expect("load config");
        assert_eq!(
            config.profiles.keys().cloned().collect::<Vec<_>>(),
            vec![name("ci")],
            "the login takes over the pin-only entry"
        );
        let entry = &config.profiles[&name("ci")];
        assert_eq!(entry.server, server);
        assert_eq!(entry.email.as_deref(), Some("ci@example.com"));
        assert_eq!(entry.ca_pem.as_deref(), Some(ca_pem.as_str()));
        assert_eq!(config.default_profile, Some(name("ci")));
        let creds = load_credentials(&dirs).await.expect("load credentials");
        assert_eq!(creds.tokens[&name("ci")].token.expose_secret(), "new-tok");
    }

    #[test]
    fn discovered_url_is_stored_in_the_normalized_form() {
        for (advertised, manual) in [
            ("https://ctrl.local:443", "https://ctrl.local"),
            ("https://ctrl.local:443/", "https://ctrl.local"),
            ("https://ctrl.local:8443/", "https://ctrl.local:8443"),
        ] {
            let controller =
                uptrakit_zeroconf::DiscoveredController::new(advertised.into(), None, None);
            let discovered = capture_discovered_url(&controller).expect("valid URL");
            let typed = capture_server_url(manual, ServerUrlSource::Flag).expect("valid URL");
            assert_eq!(discovered, typed, "advertised {advertised}");
            assert_ne!(discovered, advertised, "advertised {advertised}");
        }
    }

    fn origins_absent() -> GlobalOrigins {
        GlobalOrigins {
            server: ArgOrigin::Absent,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Absent,
        }
    }

    /// The server that login resolves from an accepted discovery result is
    /// the normalized URL, and the result itself is kept for the TXT
    /// fingerprint cross-check.
    #[tokio::test]
    async fn resolve_login_server_returns_the_normalized_discovered_url() {
        let (server, discovered) = resolve_login_server(
            None,
            origins_absent(),
            LoginSeed::NoSeedDiscover,
            true,
            true,
            || async {
                Result::Ok(Some(uptrakit_zeroconf::DiscoveredController::new(
                    "https://ctrl.local:443/".into(),
                    None,
                    Some("ab".into()),
                )))
            },
        )
        .await
        .expect("discovery accepted");
        assert_eq!(server, "https://ctrl.local");
        let discovered = discovered.expect("the result is kept");
        assert_eq!(discovered.url, "https://ctrl.local:443/");
        assert_eq!(discovered.ca_fingerprint.as_deref(), Some("ab"));
    }

    #[tokio::test]
    async fn resolve_login_server_without_a_terminal_fails_before_discovery() {
        let err = resolve_login_server(
            None,
            origins_absent(),
            LoginSeed::NoSeedDiscover,
            true,
            false,
            || async { panic!("discovery must not run without a terminal") },
        )
        .await
        .expect_err("no terminal");
        assert!(err.to_string().contains("interactive terminal"), "{err}");
    }

    #[tokio::test]
    async fn resolve_login_server_override_skips_discovery() {
        let (server, discovered) = resolve_login_server(
            Some("https://ctrl.local:443/"),
            origins_absent(),
            LoginSeed::NoSeedDiscover,
            true,
            true,
            || async { panic!("an override skips discovery") },
        )
        .await
        .expect("override");
        assert_eq!(server, "https://ctrl.local");
        assert!(discovered.is_none());
    }

    #[test]
    fn invalid_discovered_url_names_discovery_as_the_source() {
        let controller =
            uptrakit_zeroconf::DiscoveredController::new("ftp://ctrl.local".into(), None, None);
        let err = capture_discovered_url(&controller).expect_err("ftp must fail the gate");
        assert!(matches!(
            err.current_context(),
            CliError::InvalidServerUrl(crate::profile::InvalidServerUrl::InvalidScheme {
                origin: ServerUrlSource::Discovery,
                ..
            })
        ));
    }

    // Not start_paused: this test performs a real HTTP round-trip against a
    // MockServer (establish_ca_trust -> fetch_ca) that must actually
    // complete, unlike the other three login_* tests here which either do
    // no network I/O or assert zero calls before any fetch. A paused clock
    // breaks that live TCP connection (reqwest reports "error sending
    // request" instead of a completed response) even though it never
    // observably sleeps.
    #[tokio::test]
    async fn login_aborted_tofu_prints_no_trusted_line_and_stores_nothing() {
        let (_cfg, _state, dirs) = temp_dirs();

        let pem = {
            let key_pair =
                rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("key pair");
            let params = rcgen::CertificateParams::default();
            params.self_signed(&key_pair).expect("self-signed").pem()
        };
        let server = MockServer::start_async().await;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(pem.as_str());
        });

        let wrong_fp = "0".repeat(64);
        let origins = origins(ArgOrigin::Flag, ArgOrigin::Absent);
        let err = login(
            &dirs,
            Some(&server.base_url()),
            None,
            origins,
            false,
            Some(wrong_fp),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("CA fingerprint mismatch"));

        let config = load_config(&dirs).await.expect("load config");
        assert!(
            config.profiles.is_empty(),
            "aborted TOFU login must store nothing"
        );
    }

    async fn seed_profile_for_login(dirs: &AppDirs, name_str: &str, server: &str, token: &str) {
        let profile_name = name(name_str);
        let mut config = load_config(dirs).await.unwrap_or_default();
        config.profiles.insert(
            profile_name.clone(),
            ProfileConfig::new(
                server.to_string(),
                Some(format!("{name_str}@example.com")),
                None,
            ),
        );
        save_config(dirs, &config).await.expect("save config");

        let mut creds = load_credentials(dirs).await.unwrap_or_default();
        creds.tokens.insert(
            profile_name,
            ProfileCredential::new(SecretString::new(token)),
        );
        save_credentials(dirs, &creds)
            .await
            .expect("save credentials");
    }
}

#[cfg(test)]
mod login_write_on_success_tests {
    use super::*;
    use crate::store::save_credentials;
    use httpmock::prelude::*;

    fn temp_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve AppDirs");
        (config_dir, state_dir, dirs)
    }

    fn name(s: &str) -> ProfileName {
        s.parse().expect("valid profile name")
    }

    fn origins(server: ArgOrigin, profile: ArgOrigin) -> GlobalOrigins {
        GlobalOrigins {
            server,
            token: ArgOrigin::Absent,
            profile,
        }
    }

    /// What [`write_collect`] returns: the name of the written profile and
    /// each notice that the write gave.
    #[derive(Debug)]
    struct Written {
        target_name: ProfileName,
        notices: Vec<String>,
    }

    /// Run [`write_login_result`] and collect the notices that it gives.
    async fn write_collect(
        dirs: &AppDirs,
        server: &str,
        login_target: Option<&ProfileName>,
        canonical_email: &str,
        candidate: Option<&str>,
        resolved: Option<&str>,
        access_token: SecretString,
    ) -> Result<Written> {
        let mut notices = Vec::new();
        let target_name = write_login_result(
            dirs,
            server,
            login_target,
            canonical_email,
            LoginPins {
                candidate,
                resolved,
            },
            access_token,
            &mut |line| notices.push(line.to_string()),
        )
        .await?;
        Ok(Written {
            target_name,
            notices,
        })
    }

    async fn seed_full(dirs: &AppDirs, name_str: &str, server: &str, email: &str, token: &str) {
        let profile_name = name(name_str);
        let mut config = load_config(dirs).await.unwrap_or_default();
        config.profiles.insert(
            profile_name.clone(),
            ProfileConfig::new(server.to_string(), Some(email.to_string()), None),
        );
        save_config(dirs, &config).await.expect("save config");

        let mut creds = load_credentials(dirs).await.unwrap_or_default();
        creds.tokens.insert(
            profile_name,
            ProfileCredential::new(SecretString::new(token)),
        );
        save_credentials(dirs, &creds)
            .await
            .expect("save credentials");
    }

    async fn seed_pin_only(dirs: &AppDirs, name_str: &str, server: &str, pin: &str) {
        let profile_name = name(name_str);
        let mut config = load_config(dirs).await.unwrap_or_default();
        config.profiles.insert(
            profile_name,
            ProfileConfig::new(server.to_string(), None, Some(pin.to_string())),
        );
        save_config(dirs, &config).await.expect("save config");
    }

    async fn seed_orphan_credential(dirs: &AppDirs, name_str: &str, token: &str) {
        let profile_name = name(name_str);
        let mut creds = load_credentials(dirs).await.unwrap_or_default();
        creds.tokens.insert(
            profile_name,
            ProfileCredential::new(SecretString::new(token)),
        );
        save_credentials(dirs, &creds)
            .await
            .expect("save credentials");
    }

    fn mock_auth_me(server: &MockServer, email: &str) {
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/auth/me");
            then.status(200).json_body(serde_json::json!({
                "id": "550e8400-e29b-41d4-a716-446655440000",
                "email": email,
                "first_name": "Test",
                "last_name": "User",
                "actions": ["settings:read"],
                "authority": "ok",
                "has_pending_email_change": false,
            }));
        });
    }

    fn mock_device_flow(server: &MockServer, access_token: &str) {
        server.mock(|when, then| {
            when.method(POST).path("/api/v1/oauth/device_authorization");
            then.status(200).json_body(serde_json::json!({
                "device_code": "dev-code",
                "user_code": "USER-CODE",
                "verification_uri": server.url("/verify"),
                "verification_uri_complete": server.url("/verify?code=USER-CODE"),
                "expires_in": 600,
                "interval": 0,
            }));
        });
        server.mock(|when, then| {
            when.method(POST).path("/api/v1/oauth/token");
            then.status(200).json_body(serde_json::json!({
                "access_token": access_token,
                "token_type": "Bearer",
            }));
        });
    }

    // -- determine_login_write_target ------------------------------------

    #[test]
    fn refresh_in_place_same_identity_email_case_drift_and_server_trailing_slash() {
        let mut config = Config::default();
        config.profiles.insert(
            name("mine"),
            ProfileConfig::new(
                "https://ctrl.example.com".to_string(),
                Some("user@example.com".to_string()),
                None,
            ),
        );

        // The caller normalizes the server (login() runs capture_server_url
        // before this is ever called) and canonicalizes the email
        // (MaskedEmail::canonical_form) before calling
        // determine_login_write_target, so both a trailing-slash server and
        // a mixed-case email arrive already normalized here — this proves
        // the *stored* mixed-case-at-storage-time entry ("user@example.com"
        // already lowercase) still matches a freshly-canonicalized lookup.
        let target = determine_login_write_target(
            &config,
            None,
            &MaskedEmail::canonical_form("User@Example.com"),
            "https://ctrl.example.com",
        )
        .expect("must resolve");
        assert!(matches!(target, LoginWriteTarget::Refresh(n) if n == name("mine")));
    }

    #[test]
    fn explicit_profile_different_identity_hard_errors() {
        let mut config = Config::default();
        config.profiles.insert(
            name("work"),
            ProfileConfig::new(
                "https://ctrl.example.com".to_string(),
                Some("alice@example.com".to_string()),
                None,
            ),
        );

        let err = determine_login_write_target(
            &config,
            Some(&name("work")),
            "bob@example.com",
            "https://ctrl.example.com",
        )
        .unwrap_err();
        assert!(err.to_string().contains("different identity"));
    }

    #[test]
    fn explicit_profile_for_identity_stored_under_different_name_hard_errors() {
        let mut config = Config::default();
        config.profiles.insert(
            name("existing"),
            ProfileConfig::new(
                "https://ctrl.example.com".to_string(),
                Some("alice@example.com".to_string()),
                None,
            ),
        );

        let err = determine_login_write_target(
            &config,
            Some(&name("brand-new")),
            "alice@example.com",
            "https://ctrl.example.com",
        )
        .unwrap_err();
        assert!(err.to_string().contains("existing"));
    }

    #[test]
    fn derived_name_collision_with_different_identity_hard_errors() {
        let (host, port) = ("ctrl.example.com", None);
        let derived = derive_default_profile_name("alice@example.com", host, port);

        let mut config = Config::default();
        config.profiles.insert(
            derived,
            ProfileConfig::new(
                "https://ctrl.example.com".to_string(),
                Some("bob@example.com".to_string()),
                None,
            ),
        );

        let err = determine_login_write_target(
            &config,
            None,
            "alice@example.com",
            "https://ctrl.example.com",
        )
        .unwrap_err();
        assert!(err.to_string().contains("different identity"));
    }

    #[test]
    fn derived_name_pin_only_different_server_hard_errors() {
        let (host, port) = ("ctrl.example.com", None);
        let derived = derive_default_profile_name("alice@example.com", host, port);

        let mut config = Config::default();
        config.profiles.insert(
            derived,
            ProfileConfig::new(
                "https://other.example.com".to_string(),
                None,
                Some("pin".to_string()),
            ),
        );

        let err = determine_login_write_target(
            &config,
            None,
            "alice@example.com",
            "https://ctrl.example.com",
        )
        .unwrap_err();
        assert!(err.to_string().contains("different server"));
    }

    #[test]
    fn explicit_profile_pin_only_same_server_upgrades_in_place() {
        let mut config = Config::default();
        config.profiles.insert(
            name("pinned"),
            ProfileConfig::new(
                "https://ctrl.example.com".to_string(),
                None,
                Some("pin".to_string()),
            ),
        );

        let target = determine_login_write_target(
            &config,
            Some(&name("pinned")),
            "alice@example.com",
            "https://ctrl.example.com",
        )
        .expect("must resolve");
        assert!(matches!(target, LoginWriteTarget::UpgradePinOnly(n) if n == name("pinned")));
    }

    #[test]
    fn explicit_profile_pin_only_same_server_but_identity_owned_elsewhere_hard_errors() {
        let mut config = Config::default();
        config.profiles.insert(
            name("alice-ctrl"),
            ProfileConfig::new(
                "https://ctrl.example.com".to_string(),
                Some("alice@example.com".to_string()),
                None,
            ),
        );
        config.profiles.insert(
            name("mypin"),
            ProfileConfig::new(
                "https://ctrl.example.com".to_string(),
                None,
                Some("pin".to_string()),
            ),
        );

        let err = determine_login_write_target(
            &config,
            Some(&name("mypin")),
            "alice@example.com",
            "https://ctrl.example.com",
        )
        .unwrap_err();
        assert!(err.to_string().contains("alice-ctrl"));
    }

    /// One identity is the pair (server, email): the same email on another
    /// Controller is a different identity and owns nothing here.
    #[test]
    fn explicit_new_profile_for_same_email_on_another_controller_creates() {
        let mut config = Config::default();
        config.profiles.insert(
            name("prod"),
            ProfileConfig::new(
                "https://a.example.com".to_string(),
                Some("alice@example.com".to_string()),
                None,
            ),
        );

        let target = determine_login_write_target(
            &config,
            Some(&name("staging")),
            "alice@example.com",
            "https://b.example.com",
        )
        .expect("the same email on another Controller is not a collision");
        assert!(matches!(target, LoginWriteTarget::Create(n) if n == name("staging")));
    }

    #[test]
    fn explicit_pin_only_profile_for_same_email_on_another_controller_upgrades() {
        let mut config = Config::default();
        config.profiles.insert(
            name("prod"),
            ProfileConfig::new(
                "https://a.example.com".to_string(),
                Some("alice@example.com".to_string()),
                None,
            ),
        );
        config.profiles.insert(
            name("pinned"),
            ProfileConfig::new(
                "https://b.example.com".to_string(),
                None,
                Some("pin".to_string()),
            ),
        );

        let target = determine_login_write_target(
            &config,
            Some(&name("pinned")),
            "alice@example.com",
            "https://b.example.com",
        )
        .expect("the same email on another Controller is not a collision");
        assert!(matches!(target, LoginWriteTarget::UpgradePinOnly(n) if n == name("pinned")));
    }

    #[test]
    fn create_when_no_collision() {
        let config = Config::default();
        let target = determine_login_write_target(
            &config,
            Some(&name("fresh")),
            "alice@example.com",
            "https://ctrl.example.com",
        )
        .expect("must resolve");
        assert!(matches!(target, LoginWriteTarget::Create(n) if n == name("fresh")));
    }

    // -- write_login_result -----------------------------------------------

    #[tokio::test(start_paused = true)]
    async fn write_login_result_trust_state_precondition_mismatch_aborts_nothing_persisted() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";

        // candidate_pin as seen pre-grant...
        let stale_candidate = Some("stale-pin".to_string());
        // ...but the store now (post-grant) disagrees: a concurrent `auth ca
        // trust`/`auth ca forget` raced this login.
        seed_pin_only(&dirs, "sibling", server, "fresh-pin").await;

        let err = write_collect(
            &dirs,
            server,
            None,
            "alice@example.com",
            stale_candidate.as_deref(),
            None,
            SecretString::new("tok"),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("changed while logging in"));

        let config = load_config(&dirs).await.expect("load config");
        assert!(
            !config
                .profiles
                .values()
                .any(|p| p.email.as_deref() == Some("alice@example.com")),
            "nothing must be persisted on precondition mismatch"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn write_login_result_carve_out_target_pin_with_disagreeing_sibling_succeeds() {
        // Regression: an explicit `--profile` login whose target carries its
        // own pin must not be aborted by a disagreeing sibling pin at the same
        // server. Pre-grant resolves the candidate via the most-specific-pin
        // carve-out (`ca_pem_for_server`), so the in-lock recheck must apply the
        // same rule — a raw `server_scoped_pin` scan would bail on this
        // ordinary, spec-tolerated store and orphan a freshly minted token on
        // every attempt.
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";

        seed_full(&dirs, "alice", server, "alice@example.com", "old-tok").await;
        {
            let mut config = load_config(&dirs).await.unwrap();
            config.profiles.get_mut(&name("alice")).unwrap().ca_pem = Some("pin-a".to_string());
            save_config(&dirs, &config).await.unwrap();
        }
        // A disagreeing sibling at the same server: spec-tolerated, repairable.
        seed_full(&dirs, "bob", server, "bob@example.com", "bob-tok").await;
        {
            let mut config = load_config(&dirs).await.unwrap();
            config.profiles.get_mut(&name("bob")).unwrap().ca_pem = Some("pin-b".to_string());
            save_config(&dirs, &config).await.unwrap();
        }

        let outcome = write_collect(
            &dirs,
            server,
            Some(&name("alice")),
            "alice@example.com",
            Some("pin-a"), // candidate_pin the run collected via the carve-out
            None,
            SecretString::new("new-tok"),
        )
        .await
        .expect("carve-out target pin must satisfy the in-lock recheck");
        assert_eq!(outcome.target_name, name("alice"));

        let config = load_config(&dirs).await.expect("load config");
        assert_eq!(
            config.profiles[&name("alice")].ca_pem.as_deref(),
            Some("pin-a"),
            "the target keeps its own pin; the sibling is never consulted"
        );
        assert_eq!(
            config.profiles[&name("bob")].ca_pem.as_deref(),
            Some("pin-b"),
            "the disagreeing sibling is left untouched"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn write_login_result_pin_preservation_refresh_when_run_resolved_none() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";
        seed_full(&dirs, "mine", server, "alice@example.com", "old-tok").await;
        // Give the stored entry its own pin so refresh's fallback has
        // something to preserve.
        {
            let mut config = load_config(&dirs).await.unwrap();
            config.profiles.get_mut(&name("mine")).unwrap().ca_pem = Some("stored-pin".to_string());
            save_config(&dirs, &config).await.unwrap();
        }

        let outcome = write_collect(
            &dirs,
            server,
            None,
            "alice@example.com",
            Some("stored-pin"),
            None,
            SecretString::new("new-tok"),
        )
        .await
        .expect("write must succeed");
        assert_eq!(outcome.target_name, name("mine"));

        let config = load_config(&dirs).await.expect("load config");
        assert_eq!(
            config.profiles[&name("mine")].ca_pem.as_deref(),
            Some("stored-pin"),
            "refresh with no resolved pin must preserve the stored pin"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn write_login_result_upgrade_of_a_pin_only_entry_keeps_its_key_and_pin() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";
        let mut config = Config::default();
        config.profiles.insert(
            name("ci"),
            ProfileConfig::new(server.to_string(), None, Some("stored-pin".to_string())),
        );
        save_config(&dirs, &config).await.expect("seed config");

        let outcome = write_collect(
            &dirs,
            server,
            Some(&name("ci")),
            "alice@example.com",
            Some("stored-pin"),
            None,
            SecretString::new("tok"),
        )
        .await
        .expect("write must succeed");
        assert_eq!(outcome.target_name, name("ci"));
        assert!(outcome.notices.is_empty());

        let config = load_config(&dirs).await.expect("load config");
        assert_eq!(
            config.profiles.keys().cloned().collect::<Vec<_>>(),
            vec![name("ci")]
        );
        let entry = &config.profiles[&name("ci")];
        assert_eq!(entry.email.as_deref(), Some("alice@example.com"));
        assert_eq!(entry.ca_pem.as_deref(), Some("stored-pin"));
        let creds = load_credentials(&dirs).await.expect("load credentials");
        assert!(creds.tokens.contains_key(&name("ci")));
    }

    #[tokio::test(start_paused = true)]
    async fn write_login_result_born_pinned_creation_via_sibling_pin() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";

        let outcome = write_collect(
            &dirs,
            server,
            Some(&name("fresh")),
            "alice@example.com",
            None,
            Some("sibling-pin"),
            SecretString::new("tok"),
        )
        .await
        .expect("write must succeed");

        let config = load_config(&dirs).await.expect("load config");
        assert_eq!(
            config.profiles[&outcome.target_name].ca_pem.as_deref(),
            Some("sibling-pin"),
            "a resolved pin (tofu-established or a sibling's) is written on creation"
        );
    }

    /// A pin-only entry exists only while its server has no full profile: the
    /// creating login takes over the pin and deletes the entry in one write.
    #[tokio::test(start_paused = true)]
    async fn write_login_result_creation_absorbs_pin_only_entry_under_another_key() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";
        seed_pin_only(&dirs, "ctrl.example.com", server, "pin").await;
        seed_pin_only(
            &dirs,
            "other.example.com",
            "https://other.example.com",
            "other-pin",
        )
        .await;

        let outcome = write_collect(
            &dirs,
            server,
            Some(&name("ci")),
            "alice@example.com",
            Some("pin"),
            Some("pin"),
            SecretString::new("tok"),
        )
        .await
        .expect("write must succeed");
        assert_eq!(outcome.target_name, name("ci"));
        assert!(outcome.notices.is_empty());

        let config = load_config(&dirs).await.expect("load config");
        assert_eq!(
            config.profiles.keys().cloned().collect::<Vec<_>>(),
            vec![name("ci"), name("other.example.com")],
            "only the pin-only entry of the login's own server is absorbed"
        );
        assert_eq!(
            config.profiles[&name("ci")].ca_pem.as_deref(),
            Some("pin"),
            "the created profile is born pinned"
        );
    }

    /// The stray token of an absorbed entry is live on the Controller, so it
    /// must stay in the store, listed as an orphaned credential.
    #[tokio::test(start_paused = true)]
    async fn write_login_result_refresh_absorbs_pin_only_entry_and_keeps_its_stray_credential() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";
        seed_full(&dirs, "mine", server, "alice@example.com", "old-tok").await;
        seed_pin_only(&dirs, "ctrl.example.com", server, "pin").await;
        seed_orphan_credential(&dirs, "ctrl.example.com", "leftover-tok").await;

        let outcome = write_collect(
            &dirs,
            server,
            None,
            "alice@example.com",
            Some("pin"),
            Some("pin"),
            SecretString::new("new-tok"),
        )
        .await
        .expect("write must succeed");
        assert_eq!(outcome.target_name, name("mine"));
        assert!(
            outcome.notices.is_empty(),
            "no stored token was overwritten"
        );

        let config = load_config(&dirs).await.expect("load config");
        let creds = load_credentials(&dirs).await.expect("load credentials");
        assert_eq!(
            config.profiles.keys().cloned().collect::<Vec<_>>(),
            vec![name("mine")]
        );
        assert_eq!(
            config.profiles[&name("mine")].ca_pem.as_deref(),
            Some("pin")
        );
        assert_eq!(
            classify_rows(&config, &creds).get(&name("ctrl.example.com")),
            Some(&ProfileRowState::OrphanedCredential)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn write_login_result_pin_set_while_the_run_had_none_aborts_nothing_persisted() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";
        // The run collected no candidate pin, but a concurrent `auth ca
        // trust` stored one for the server before the write.
        seed_pin_only(&dirs, "sibling", server, "fresh-pin").await;

        let err = write_collect(
            &dirs,
            server,
            None,
            "alice@example.com",
            None,
            None,
            SecretString::new("tok"),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("changed while logging in"));

        let (config, creds) = crate::store::read_store_unlocked(&dirs).expect("read store");
        assert!(
            !config.profiles.values().any(|p| p.email.is_some()),
            "nothing must be persisted on precondition mismatch"
        );
        assert!(creds.tokens.is_empty(), "no token must be stored");
    }

    #[tokio::test(start_paused = true)]
    async fn write_login_result_displaced_notice_comes_before_the_token_write() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";
        seed_orphan_credential(&dirs, "fresh", "leftover-tok").await;

        // Record the stored token of the target key at the time of each
        // notice.
        let mut seen: Vec<(String, String)> = Vec::new();
        let target_name = write_login_result(
            &dirs,
            server,
            Some(&name("fresh")),
            "alice@example.com",
            LoginPins {
                candidate: None,
                resolved: None,
            },
            SecretString::new("new-tok"),
            &mut |line| {
                let (_config, creds) =
                    crate::store::read_store_unlocked(&dirs).expect("read store");
                let stored = creds.tokens[&name("fresh")]
                    .token
                    .expose_secret()
                    .to_string();
                seen.push((line.to_string(), stored));
            },
        )
        .await
        .expect("write must succeed");

        assert_eq!(target_name, name("fresh"));
        assert_eq!(
            seen,
            vec![(
                displaced_token_notice(&name("fresh")),
                "leftover-tok".to_string()
            )],
            "the notice must come once, while the store still holds the displaced token"
        );
        let creds = load_credentials(&dirs).await.expect("load credentials");
        assert_eq!(
            creds.tokens[&name("fresh")].token.expose_secret(),
            "new-tok"
        );
    }

    #[test]
    fn displaced_token_notice_names_the_key_and_the_remedy() {
        let notice = displaced_token_notice(&name("fresh"));
        assert!(notice.contains("profile 'fresh'"), "got: {notice}");
        assert!(
            notice.contains("remains live on the Controller"),
            "got: {notice}"
        );
        assert!(
            notice.contains("uptrakit auth token list --profile fresh"),
            "got: {notice}"
        );
        assert!(
            notice.contains("cli-{host}-{date}-{6-hex}"),
            "got: {notice}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn write_login_result_no_notice_on_plain_refresh() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";
        seed_full(&dirs, "mine", server, "alice@example.com", "old-tok").await;

        let outcome = write_collect(
            &dirs,
            server,
            None,
            "alice@example.com",
            None,
            None,
            SecretString::new("new-tok"),
        )
        .await
        .expect("write must succeed");
        assert!(outcome.notices.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn write_login_result_displaced_notice_on_orphaned_target_key() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";
        // No config entry, but a stray credential sits at the exact key
        // this login's derived/explicit name will land on.
        seed_orphan_credential(&dirs, "fresh", "leftover-tok").await;

        let outcome = write_collect(
            &dirs,
            server,
            Some(&name("fresh")),
            "alice@example.com",
            None,
            None,
            SecretString::new("new-tok"),
        )
        .await
        .expect("write must succeed");
        assert_eq!(
            outcome.notices,
            vec![displaced_token_notice(&name("fresh"))]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn write_login_result_displaced_notice_on_pin_only_stray_credential_target() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";
        seed_pin_only(&dirs, "fresh", server, "pin").await;
        // Same-key stray credential residue on top of the pin-only entry.
        seed_orphan_credential(&dirs, "fresh", "leftover-tok").await;

        let outcome = write_collect(
            &dirs,
            server,
            Some(&name("fresh")),
            "alice@example.com",
            Some("pin"),
            Some("pin"),
            SecretString::new("new-tok"),
        )
        .await
        .expect("write must succeed");
        assert_eq!(
            outcome.notices,
            vec![displaced_token_notice(&name("fresh"))]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn write_login_result_always_sets_default() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";
        seed_full(
            &dirs,
            "other",
            "https://other.example.com",
            "other@example.com",
            "tok",
        )
        .await;
        {
            let mut config = load_config(&dirs).await.unwrap();
            config.default_profile = Some(name("other"));
            save_config(&dirs, &config).await.unwrap();
        }

        let outcome = write_collect(
            &dirs,
            server,
            Some(&name("fresh")),
            "alice@example.com",
            None,
            None,
            SecretString::new("tok"),
        )
        .await
        .expect("write must succeed");

        let config = load_config(&dirs).await.expect("load config");
        assert_eq!(config.default_profile, Some(outcome.target_name));
    }

    #[tokio::test(start_paused = true)]
    async fn write_login_result_uses_fresh_state_not_a_stale_pre_lock_snapshot() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = "https://ctrl.example.com";
        let (host, port) = ("ctrl.example.com", None);
        let derived = derive_default_profile_name("alice@example.com", host, port);

        // Nothing stored when candidate_pin (None) was captured pre-grant.
        // A concurrent write lands a colliding different-identity profile
        // at the exact derived key before write_login_result's lock is
        // acquired. Since determine_login_write_target is only ever called
        // against the fresh in-lock re-read, this must be caught.
        seed_full(
            &dirs,
            derived.as_str(),
            server,
            "bob@example.com",
            "bob-tok",
        )
        .await;

        let err = write_collect(
            &dirs,
            server,
            None,
            "alice@example.com",
            None,
            None,
            SecretString::new("tok"),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("different identity"));
    }

    // -- login() end-to-end (real mock OAuth device flow + /auth/me) ------
    //
    // Not start_paused: these drive a real MockServer HTTP round-trip
    // (device_authorization -> poll -> /auth/me), which a paused clock
    // breaks (reqwest reports a failed send rather than a completed
    // response) even though the poll interval here is 0.

    #[tokio::test]
    async fn login_end_to_end_creates_profile_and_sets_default() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = MockServer::start_async().await;
        mock_device_flow(&server, "granted-tok");
        mock_auth_me(&server, "alice@example.com");

        let origins = origins(ArgOrigin::Flag, ArgOrigin::Absent);
        login(&dirs, Some(&server.base_url()), None, origins, false, None)
            .await
            .expect("login should succeed");

        let config = load_config(&dirs).await.expect("load config");
        let (name, profile) = config
            .profiles
            .iter()
            .find(|(_, p)| p.email.as_deref() == Some("alice@example.com"))
            .expect("profile must be stored");
        assert_eq!(profile.server, server.base_url());
        assert_eq!(config.default_profile.as_ref(), Some(name));

        let creds = load_credentials(&dirs).await.expect("load credentials");
        assert!(creds.tokens.contains_key(name));
    }

    #[tokio::test]
    async fn login_end_to_end_refreshes_in_place_across_case_and_slash_normalization() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = MockServer::start_async().await;
        mock_device_flow(&server, "granted-tok-2");
        // Server returns the email in a different case than stored.
        mock_auth_me(&server, "Alice@Example.com");

        seed_full(
            &dirs,
            "mine",
            &server.base_url(),
            "alice@example.com",
            "old-tok",
        )
        .await;

        let origins = origins(ArgOrigin::Flag, ArgOrigin::Absent);
        let trailing_slash_server = format!("{}/", server.base_url());
        login(
            &dirs,
            Some(&trailing_slash_server),
            None,
            origins,
            false,
            None,
        )
        .await
        .expect("login should succeed");

        let config = load_config(&dirs).await.expect("load config");
        assert_eq!(
            config.profiles.len(),
            1,
            "must refresh the existing profile in place, not create a second one"
        );
        assert!(config.profiles.contains_key(&name("mine")));
    }

    #[tokio::test]
    async fn login_end_to_end_failed_auth_me_persists_nothing() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = MockServer::start_async().await;
        mock_device_flow(&server, "granted-tok-3");
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/auth/me");
            then.status(500).body("internal error");
        });

        let origins = origins(ArgOrigin::Flag, ArgOrigin::Absent);
        let err = login(&dirs, Some(&server.base_url()), None, origins, false, None)
            .await
            .unwrap_err();
        let _ = err;

        let config = load_config(&dirs).await.expect("load config");
        assert!(
            config.profiles.is_empty(),
            "a failed /auth/me must persist nothing"
        );
    }
}

#[cfg(test)]
mod orphan_token_warning_tests {
    use super::*;

    fn name(s: &str) -> ProfileName {
        s.parse().expect("valid profile name")
    }

    fn origins(server: ArgOrigin, token: ArgOrigin, profile: ArgOrigin) -> GlobalOrigins {
        GlobalOrigins {
            server,
            token,
            profile,
        }
    }

    fn all_absent() -> GlobalOrigins {
        origins(ArgOrigin::Absent, ArgOrigin::Absent, ArgOrigin::Absent)
    }

    // -- client_name_suffix ------------------------------------------------

    #[test]
    fn client_name_suffix_is_six_lowercase_hex_chars_and_differs_across_calls() {
        let a = client_name_suffix();
        let b = client_name_suffix();

        assert_eq!(a.len(), 6);
        assert!(
            a.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(a, b, "two invocations must produce different suffixes");
    }

    #[test]
    fn login_client_name_carries_the_suffix_shape() {
        let host = "myhost";
        let date = "2026-09-04";
        let client_name = format!("cli-{host}-{date}-{}", client_name_suffix());

        let suffix = client_name
            .strip_prefix(&format!("cli-{host}-{date}-"))
            .expect("must carry the -{6hex} suffix after host-date");
        assert_eq!(suffix.len(), 6);
        assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()));
    }

    // -- compute_orphan_form (identity-keyed, not just server) -------------

    #[test]
    fn compute_orphan_form_immediate_when_full_same_server_same_identity_profile_survives() {
        let mut config = Config::default();
        config.profiles.insert(
            name("prod"),
            ProfileConfig::new(
                "https://ctrl.example.com".to_string(),
                Some("alice@example.com".to_string()),
                None,
            ),
        );

        let form = compute_orphan_form(&config, "https://ctrl.example.com", "alice@example.com");
        assert_eq!(
            form,
            OrphanForm::Immediate {
                profile_name: name("prod")
            }
        );
    }

    #[test]
    fn compute_orphan_form_deferred_when_no_full_same_server_same_identity_profile_survives() {
        let config = Config::default();
        let form = compute_orphan_form(&config, "https://ctrl.example.com", "alice@example.com");
        assert_eq!(form, OrphanForm::Deferred);
    }

    /// Negative control proving the keying is on *identity*, not just
    /// server: a full profile survives at the exact same server, but for a
    /// different identity — it must not be named. If identity keying were
    /// dropped (falling back to a server-only match), this would wrongly
    /// resolve to `Immediate { "bob-profile" }`.
    #[test]
    fn compute_orphan_form_deferred_when_different_identity_survives_at_same_server() {
        let mut config = Config::default();
        config.profiles.insert(
            name("bob-profile"),
            ProfileConfig::new(
                "https://ctrl.example.com".to_string(),
                Some("bob@example.com".to_string()),
                None,
            ),
        );

        let form = compute_orphan_form(&config, "https://ctrl.example.com", "alice@example.com");
        assert_eq!(form, OrphanForm::Deferred);
    }

    // -- orphan_token_warning_lines: matrix ---------------------------------

    #[test]
    fn immediate_form_names_the_profile_on_both_remedy_commands() {
        let lines = orphan_token_warning_lines(
            "cli-host-2026-09-04-abc123",
            &OrphanForm::Immediate {
                profile_name: name("prod"),
            },
            all_absent(),
        );
        let joined = lines.join("\n");

        assert!(joined.contains("cli-host-2026-09-04-abc123"));
        assert!(joined.contains("uptrakit auth token list --profile prod"));
        assert!(joined.contains("uptrakit auth token revoke <id> --profile prod"));
        assert!(
            !joined.contains("next successful login"),
            "immediate form must not use the deferred remedy wording"
        );
    }

    #[test]
    fn deferred_form_uses_next_login_remedy_without_a_profile_flag() {
        let lines = orphan_token_warning_lines(
            "cli-host-2026-09-04-abc123",
            &OrphanForm::Deferred,
            all_absent(),
        );
        let joined = lines.join("\n");

        assert!(joined.contains("cli-host-2026-09-04-abc123"));
        assert!(
            joined
                .to_lowercase()
                .contains("after your next successful login to this controller")
        );
        assert!(joined.contains("uptrakit auth token list`"));
        assert!(joined.contains("uptrakit auth token revoke <id>`"));
        assert!(
            !joined.contains("--profile"),
            "deferred form must never reference --profile"
        );
    }

    #[test]
    fn deferred_form_never_names_a_different_identitys_surviving_profile() {
        // Guards the pairing between compute_orphan_form and the message
        // builder: a Deferred form (as returned when only a different
        // identity's profile survives) must never leak that profile's name.
        let lines = orphan_token_warning_lines(
            "cli-host-2026-09-04-abc123",
            &OrphanForm::Deferred,
            all_absent(),
        );
        let joined = lines.join("\n");
        assert!(!joined.contains("bob-profile"));
    }

    #[test]
    fn unset_server_prefix_present_on_both_forms_when_server_is_env() {
        let origins = origins(ArgOrigin::Env, ArgOrigin::Absent, ArgOrigin::Absent);

        let immediate = orphan_token_warning_lines(
            "cli-host-2026-09-04-abc123",
            &OrphanForm::Immediate {
                profile_name: name("prod"),
            },
            origins,
        )
        .join("\n");
        let deferred = orphan_token_warning_lines(
            "cli-host-2026-09-04-abc123",
            &OrphanForm::Deferred,
            origins,
        )
        .join("\n");

        assert!(immediate.contains("unset UPTRAKIT_SERVER"));
        assert!(deferred.contains("unset UPTRAKIT_SERVER"));
    }

    #[test]
    fn unset_token_prefix_present_on_both_forms_when_token_is_env() {
        let origins = origins(ArgOrigin::Absent, ArgOrigin::Env, ArgOrigin::Absent);

        let immediate = orphan_token_warning_lines(
            "cli-host-2026-09-04-abc123",
            &OrphanForm::Immediate {
                profile_name: name("prod"),
            },
            origins,
        )
        .join("\n");
        let deferred = orphan_token_warning_lines(
            "cli-host-2026-09-04-abc123",
            &OrphanForm::Deferred,
            origins,
        )
        .join("\n");

        assert!(immediate.contains("unset UPTRAKIT_TOKEN"));
        assert!(deferred.contains("unset UPTRAKIT_TOKEN"));
    }

    #[test]
    fn unset_profile_prefix_only_on_deferred_form_when_profile_is_env() {
        let origins = origins(ArgOrigin::Absent, ArgOrigin::Absent, ArgOrigin::Env);

        let immediate = orphan_token_warning_lines(
            "cli-host-2026-09-04-abc123",
            &OrphanForm::Immediate {
                profile_name: name("prod"),
            },
            origins,
        )
        .join("\n");
        let deferred = orphan_token_warning_lines(
            "cli-host-2026-09-04-abc123",
            &OrphanForm::Deferred,
            origins,
        )
        .join("\n");

        assert!(
            !immediate.contains("unset UPTRAKIT_PROFILE"),
            "an explicit --profile flag outranks the env var, so immediate form must not prefix it"
        );
        assert!(deferred.contains("unset UPTRAKIT_PROFILE"));
    }

    #[test]
    fn flag_sourced_globals_get_no_unset_prefix() {
        let origins = origins(ArgOrigin::Flag, ArgOrigin::Flag, ArgOrigin::Flag);

        let immediate = orphan_token_warning_lines(
            "cli-host-2026-09-04-abc123",
            &OrphanForm::Immediate {
                profile_name: name("prod"),
            },
            origins,
        )
        .join("\n");
        let deferred = orphan_token_warning_lines(
            "cli-host-2026-09-04-abc123",
            &OrphanForm::Deferred,
            origins,
        )
        .join("\n");

        assert!(!immediate.contains("unset "));
        assert!(!deferred.contains("unset "));
    }
}

#[cfg(test)]
mod switch_and_list_tests {
    use super::*;
    use crate::output::{OutputFormat, emit};
    use crate::store::save_credentials;

    fn temp_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve AppDirs");
        (config_dir, state_dir, dirs)
    }

    fn name(s: &str) -> ProfileName {
        s.parse().expect("valid name")
    }

    async fn seed_two(dirs: &AppDirs) {
        let mut config = Config::default();
        config.profiles.insert(
            name("a"),
            ProfileConfig::new("https://a.example.com".into(), Some("a@e.com".into()), None),
        );
        config.profiles.insert(
            name("b"),
            ProfileConfig::new("https://b.example.com".into(), Some("b@e.com".into()), None),
        );
        config.default_profile = Some(name("a"));
        save_config(dirs, &config).await.expect("save config");
    }

    #[tokio::test(start_paused = true)]
    async fn switch_sets_default() {
        let (_c, _s, dirs) = temp_dirs();
        seed_two(&dirs).await;
        switch(&dirs, name("b")).await.expect("switch");
        let config = load_config(&dirs).await.expect("load");
        assert_eq!(config.default_profile, Some(name("b")));
    }

    async fn seed_five(dirs: &AppDirs) {
        let mut config = Config::default();
        config.profiles.insert(
            name("alice"),
            ProfileConfig::new(
                "https://a.example.com".into(),
                Some("alice@e.com".into()),
                None,
            ),
        );
        config.profiles.insert(
            name("bob"),
            ProfileConfig::new(
                "https://b.example.com".into(),
                Some("bob@e.com".into()),
                None,
            ),
        );
        config.profiles.insert(
            name("ctl.example.com"),
            ProfileConfig::new("https://ctl.example.com".into(), None, Some("pem".into())),
        );
        config.profiles.insert(
            name("stray.example.com"),
            ProfileConfig::new("https://stray.example.com".into(), None, Some("pem".into())),
        );
        config.default_profile = Some(name("alice"));
        save_config(dirs, &config).await.expect("save config");
        let mut creds = Credentials::default();
        for (n, t) in [
            ("alice", "tok-alice-7c1f"),
            ("stray.example.com", "tok-stray-9e2d"),
            ("ghost", "tok-ghost-41ab"),
        ] {
            creds
                .tokens
                .insert(name(n), ProfileCredential::new(SecretString::new(t)));
        }
        save_credentials(dirs, &creds).await.expect("save creds");
    }

    const TOKENS: [&str; 3] = ["tok-alice-7c1f", "tok-stray-9e2d", "tok-ghost-41ab"];

    #[tokio::test(start_paused = true)]
    async fn list_json_has_five_rows_with_states_and_no_tokens() {
        let (_c, _s, dirs) = temp_dirs();
        seed_five(&dirs).await;
        let output = list(&dirs).await.expect("list");
        let mut out = Vec::new();
        let mut err = Vec::new();
        emit(OutputFormat::Json, &output, &[], &mut out, &mut err).expect("emit");
        assert!(err.is_empty());
        let text = String::from_utf8(out).expect("utf8");
        for t in TOKENS {
            assert!(!text.contains(t));
        }
        let v: serde_json::Value = serde_json::from_str(&text).expect("one json document");
        assert_eq!(
            v,
            serde_json::json!([
                {"name":"alice","server":"https://a.example.com","email":"alice@e.com","state":"ok","default":true},
                {"name":"bob","server":"https://b.example.com","email":"bob@e.com","state":"no_token","default":false},
                {"name":"ctl.example.com","server":"https://ctl.example.com","state":"pin_only","default":false},
                {"name":"ghost","state":"orphaned_credential","default":false},
                {"name":"stray.example.com","server":"https://stray.example.com","state":"pin_only_stray_credential","default":false},
            ])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn list_human_renders_all_five_states_without_tokens() {
        let (_c, _s, dirs) = temp_dirs();
        seed_five(&dirs).await;
        let output = list(&dirs).await.expect("list");
        let mut out = Vec::new();
        let mut err = Vec::new();
        emit(OutputFormat::Human, &output, &[], &mut out, &mut err).expect("emit");
        assert!(err.is_empty());
        let text = String::from_utf8(out).expect("utf8");
        assert_eq!(
            text,
            "* alice https://a.example.com alice@e.com\n\
             \x20 bob https://b.example.com bob@e.com (no token)\n\
             \x20 ctl.example.com https://ctl.example.com - (pin only)\n\
             \x20 ghost - - (orphaned credential)\n\
             \x20 stray.example.com https://stray.example.com - (pin only, stray credential)\n"
        );
        for t in TOKENS {
            assert!(!text.contains(t));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn list_empty_store_renders_empty_output() {
        let (_c, _s, dirs) = temp_dirs();
        let output = list(&dirs).await.expect("list");
        assert!(output.rows.is_empty());
        assert_eq!(output.to_human_string(), "");
        let mut out = Vec::new();
        let mut err = Vec::new();
        emit(OutputFormat::Json, &output, &[], &mut out, &mut err).expect("emit");
        assert_eq!(out, b"[]\n");
    }

    #[tokio::test(start_paused = true)]
    async fn list_orphan_matching_default_key_is_not_default() {
        let (_c, _s, dirs) = temp_dirs();
        let config = Config {
            default_profile: Some(name("ghost")),
            ..Config::default()
        };
        save_config(&dirs, &config).await.expect("save config");
        let mut creds = Credentials::default();
        creds.tokens.insert(
            name("ghost"),
            ProfileCredential::new(SecretString::new("t")),
        );
        save_credentials(&dirs, &creds).await.expect("save creds");
        let output = list(&dirs).await.expect("list");
        assert_eq!(output.rows.len(), 1);
        assert!(!output.rows[0].default);
    }
}

#[cfg(test)]
mod remove_tests {
    use super::*;
    use crate::store::save_credentials;

    fn temp_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve AppDirs");
        (config_dir, state_dir, dirs)
    }

    fn name(s: &str) -> ProfileName {
        s.parse().expect("valid name")
    }

    fn full(server: &str, ca: Option<&str>) -> ProfileConfig {
        ProfileConfig::new(server.into(), Some("u@e.com".into()), ca.map(Into::into))
    }

    fn pin_only(server: &str) -> ProfileConfig {
        ProfileConfig::new(server.into(), None, Some("pem".into()))
    }

    async fn seed(dirs: &AppDirs, config: Config, cred_keys: &[&str]) {
        save_config(dirs, &config).await.expect("save config");
        let mut creds = Credentials::default();
        for k in cred_keys {
            creds.tokens.insert(
                name(k),
                ProfileCredential::new(SecretString::new("tok-secret")),
            );
        }
        save_credentials(dirs, &creds).await.expect("save creds");
    }

    fn raw(dirs: &AppDirs) -> (Vec<u8>, Vec<u8>) {
        (
            std::fs::read(dirs.config_path("config.json").expect("p")).expect("read config"),
            std::fs::read(dirs.state_path("credentials.json").expect("p")).expect("read creds"),
        )
    }

    async fn stores(dirs: &AppDirs) -> (Config, Credentials) {
        (
            load_config(dirs).await.expect("load config"),
            load_credentials(dirs).await.expect("load creds"),
        )
    }

    fn notice_text(notices: &[String]) -> String {
        let mut err = Vec::new();
        crate::output::emit_notices(notices, &mut err).expect("emit");
        String::from_utf8(err).expect("utf8")
    }

    #[tokio::test(start_paused = true)]
    async fn plain_delete_removes_key_from_both_files() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("a"), full("https://a.example.com", None));
        config
            .profiles
            .insert(name("b"), full("https://b.example.com", None));
        config.default_profile = Some(name("b"));
        seed(&dirs, config, &["a", "b"]).await;

        let notices = remove(&dirs, name("a")).await.expect("remove");
        assert!(notices.is_empty());
        let (config, creds) = stores(&dirs).await;
        assert!(!config.profiles.contains_key(&name("a")));
        assert!(config.profiles.contains_key(&name("b")));
        assert!(!creds.tokens.contains_key(&name("a")));
        assert!(creds.tokens.contains_key(&name("b")));
        assert_eq!(config.default_profile, Some(name("b")));
    }

    #[tokio::test(start_paused = true)]
    async fn orphan_credential_is_deleted() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("a"), full("https://a.example.com", None));
        config.default_profile = Some(name("a"));
        seed(&dirs, config, &["a", "ghost"]).await;

        let notices = remove(&dirs, name("ghost")).await.expect("remove");
        assert!(notices.is_empty());
        let (config, creds) = stores(&dirs).await;
        assert!(config.profiles.contains_key(&name("a")));
        assert!(!creds.tokens.contains_key(&name("ghost")));
        assert!(creds.tokens.contains_key(&name("a")));
    }

    #[tokio::test(start_paused = true)]
    async fn default_removal_error_has_switch_hint_and_changes_nothing() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("a"), full("https://a.example.com", None));
        config
            .profiles
            .insert(name("b"), full("https://b.example.com", None));
        config.default_profile = Some(name("a"));
        seed(&dirs, config, &["a", "b"]).await;
        let before = raw(&dirs);

        let err = remove(&dirs, name("a")).await.expect_err("blocked");
        let msg = format!("{err}");
        assert!(
            msg.contains("cannot remove 'a'") && msg.contains("uptrakit auth switch"),
            "unexpected message: {msg}"
        );
        assert_eq!(raw(&dirs), before);
    }

    #[tokio::test(start_paused = true)]
    async fn sole_full_profile_exception_clears_default_with_pin_only_entries_present() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("alice"), full("https://a.example.com", None));
        config
            .profiles
            .insert(name("ctl.example.com"), pin_only("https://ctl.example.com"));
        config.default_profile = Some(name("alice"));
        seed(&dirs, config, &["alice"]).await;

        let notices = remove(&dirs, name("alice")).await.expect("remove");
        assert!(notices.is_empty());
        let (config, creds) = stores(&dirs).await;
        assert!(!config.profiles.contains_key(&name("alice")));
        assert!(creds.tokens.is_empty());
        assert_eq!(config.default_profile, None);
        let ctl = config.profiles.get(&name("ctl.example.com")).expect("kept");
        assert_eq!(ctl.server, "https://ctl.example.com");
        assert_eq!(ctl.email, None);
        assert_eq!(ctl.ca_pem.as_deref(), Some("pem"));
    }

    #[tokio::test(start_paused = true)]
    async fn degradation_renames_pinned_last_of_server_and_emits_notice() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("bob"), full("https://b.example.com", None));
        config
            .profiles
            .insert(name("alice"), full("https://a.example.com", Some("PEM-A")));
        config.default_profile = Some(name("bob"));
        seed(&dirs, config, &["alice", "bob"]).await;

        let notices = remove(&dirs, name("alice")).await.expect("remove");
        let (config, creds) = stores(&dirs).await;
        assert!(!config.profiles.contains_key(&name("alice")));
        assert!(!creds.tokens.contains_key(&name("alice")));
        let survivor = config
            .profiles
            .get(&name("a.example.com"))
            .expect("survivor");
        assert_eq!(survivor.server, "https://a.example.com");
        assert_eq!(survivor.email, None);
        assert_eq!(survivor.ca_pem.as_deref(), Some("PEM-A"));
        assert_eq!(config.default_profile, Some(name("bob")));

        // Stdout separation is pinned by the binary-level test; here the
        // notice is checked on the bytes `emit_notices` writes.
        assert_eq!(
            notice_text(&notices),
            "Removed profile 'alice'. Its CA pin was kept as pin-only entry 'a.example.com'; \
             run `uptrakit auth ca forget --profile a.example.com` to drop it.\n"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn rename_fires_on_equal_name_lineage() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config.profiles.insert(
            name("ctl.example.com"),
            ProfileConfig::new(
                "https://ctl.example.com".into(),
                Some("u@e.com".into()),
                Some("PEM-C".into()),
            ),
        );
        seed(&dirs, config, &[]).await;

        let notices = remove(&dirs, name("ctl.example.com"))
            .await
            .expect("remove");
        assert_eq!(notices.len(), 1);
        let (config, _creds) = stores(&dirs).await;
        assert_eq!(config.profiles.len(), 1);
        assert!(!config.profiles.contains_key(&name("ctl.example.com")));
        let survivor = config
            .profiles
            .get(&name("ctl.example.com-a73286"))
            .expect("suffixed survivor");
        assert_eq!(survivor.email, None);
        assert_eq!(survivor.ca_pem.as_deref(), Some("PEM-C"));
    }

    #[tokio::test(start_paused = true)]
    async fn suffix_fires_against_config_holder() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config.profiles.insert(
            name("ctl.example.com"),
            pin_only("https://other.example.com"),
        );
        config.profiles.insert(
            name("victim"),
            full("https://ctl.example.com", Some("PEM-C")),
        );
        config
            .profiles
            .insert(name("bob"), full("https://b.example.com", None));
        config.default_profile = Some(name("bob"));
        seed(&dirs, config, &["victim"]).await;

        remove(&dirs, name("victim")).await.expect("remove");
        let (config, _creds) = stores(&dirs).await;
        let survivor = config
            .profiles
            .get(&name("ctl.example.com-a73286"))
            .expect("suffixed survivor");
        assert_eq!(survivor.server, "https://ctl.example.com");
        assert_eq!(
            config
                .profiles
                .get(&name("ctl.example.com"))
                .expect("holder")
                .server,
            "https://other.example.com"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn suffix_fires_against_credentials_orphan_key() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config.profiles.insert(
            name("victim"),
            full("https://ctl.example.com", Some("PEM-C")),
        );
        config
            .profiles
            .insert(name("bob"), full("https://b.example.com", None));
        config.default_profile = Some(name("bob"));
        seed(&dirs, config, &["victim", "ctl.example.com"]).await;

        remove(&dirs, name("victim")).await.expect("remove");
        let (config, creds) = stores(&dirs).await;
        assert!(
            config
                .profiles
                .contains_key(&name("ctl.example.com-a73286"))
        );
        assert!(!config.profiles.contains_key(&name("ctl.example.com")));
        assert!(creds.tokens.contains_key(&name("ctl.example.com")));
        assert!(!creds.tokens.contains_key(&name("victim")));
    }

    #[tokio::test(start_paused = true)]
    async fn exhaustion_error_aborts_leaving_store_untouched() {
        let (_c, _s, dirs) = temp_dirs();
        let host = "exhausted.example.com";
        let server = "https://exhausted.example.com";
        let mut occupying: BTreeSet<ProfileName> = BTreeSet::new();
        let empty: BTreeSet<ProfileName> = BTreeSet::new();
        // The exhaustion error names the last candidate tried, so record the
        // insertion order rather than relying on the set's sort order.
        let mut last_tried = None;
        while let Ok(candidate) =
            derive_host_form_name(&occupying, &empty, host, None, server, None)
        {
            last_tried = Some(candidate.clone());
            occupying.insert(candidate);
        }
        let mut config = Config::default();
        for (i, key) in occupying.iter().enumerate() {
            config.profiles.insert(
                key.clone(),
                pin_only(&format!("https://unrelated-{i}.example.com")),
            );
        }
        config
            .profiles
            .insert(name("victim-exhausted"), full(server, Some("pem-data")));
        seed(&dirs, config, &["victim-exhausted"]).await;
        let before = raw(&dirs);

        let err = remove(&dirs, name("victim-exhausted"))
            .await
            .expect_err("exhausted");
        let msg = format!("{err}");
        let last = last_tried.expect("candidates");
        assert!(
            msg.contains("cannot rename the surviving pinned profile")
                && msg.contains(last.as_str())
                && msg.contains("auth remove"),
            "unexpected message: {msg}"
        );
        assert_eq!(raw(&dirs), before);
    }

    #[tokio::test(start_paused = true)]
    async fn pinned_but_not_last_is_plain_delete() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("a1"), full("https://a.example.com", Some("PEM-A")));
        config
            .profiles
            .insert(name("a2"), full("https://a.example.com", Some("PEM-A")));
        config.default_profile = Some(name("a2"));
        seed(&dirs, config, &["a1", "a2"]).await;

        let notices = remove(&dirs, name("a1")).await.expect("remove");
        assert!(notices.is_empty());
        let (config, _creds) = stores(&dirs).await;
        assert_eq!(config.profiles.len(), 1);
        assert_eq!(
            config
                .profiles
                .get(&name("a2"))
                .expect("kept")
                .ca_pem
                .as_deref(),
            Some("PEM-A")
        );
    }

    /// A pin-only entry already keeps the trust for the server, so the removal
    /// must not write a second one.
    #[tokio::test(start_paused = true)]
    async fn pinned_with_a_pin_only_sibling_is_plain_delete() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("alice"), full("https://ctl.example.com", Some("pem")));
        config
            .profiles
            .insert(name("trust"), pin_only("https://ctl.example.com"));
        seed(&dirs, config, &["alice"]).await;

        let notices = remove(&dirs, name("alice")).await.expect("remove");
        assert!(notices.is_empty(), "{notices:?}");
        let (config, creds) = stores(&dirs).await;
        assert_eq!(
            config.profiles.keys().cloned().collect::<Vec<_>>(),
            vec![name("trust")]
        );
        assert_eq!(
            config.profiles[&name("trust")].ca_pem.as_deref(),
            Some("pem")
        );
        assert!(creds.tokens.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn pin_only_removal_is_plain_delete() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("ctl.example.com"), pin_only("https://ctl.example.com"));
        config
            .profiles
            .insert(name("bob"), full("https://b.example.com", None));
        config.default_profile = Some(name("bob"));
        seed(&dirs, config, &["bob"]).await;

        let notices = remove(&dirs, name("ctl.example.com"))
            .await
            .expect("remove");
        assert!(notices.is_empty());
        let (config, _creds) = stores(&dirs).await;
        assert_eq!(config.profiles.len(), 1);
        assert!(config.profiles.contains_key(&name("bob")));
    }

    #[tokio::test(start_paused = true)]
    async fn pin_only_removal_also_deletes_its_stray_credential() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("ctl.example.com"), pin_only("https://ctl.example.com"));
        config
            .profiles
            .insert(name("bob"), full("https://b.example.com", None));
        config.default_profile = Some(name("bob"));
        seed(&dirs, config, &["bob", "ctl.example.com"]).await;

        let notices = remove(&dirs, name("ctl.example.com"))
            .await
            .expect("remove");
        assert!(notices.is_empty());
        let (config, creds) = stores(&dirs).await;
        assert!(!config.profiles.contains_key(&name("ctl.example.com")));
        assert!(
            !creds.tokens.contains_key(&name("ctl.example.com")),
            "the stray credential is a live token and must not stay behind as an orphan"
        );
        assert!(creds.tokens.contains_key(&name("bob")));
    }
}

#[cfg(test)]
mod ca_status_tests {
    use super::*;
    use crate::output::OutputFormat;

    fn temp_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve AppDirs");
        (config_dir, state_dir, dirs)
    }

    fn pem() -> String {
        let key_pair =
            rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("key pair");
        rcgen::CertificateParams::default()
            .self_signed(&key_pair)
            .expect("self-signed cert")
            .pem()
    }

    fn origins(server: ArgOrigin, profile: ArgOrigin) -> GlobalOrigins {
        GlobalOrigins {
            server,
            token: ArgOrigin::Absent,
            profile,
        }
    }

    fn name(s: &str) -> ProfileName {
        s.parse().expect("valid name")
    }

    const A: &str = "https://a.example.com";
    const B: &str = "https://b.example.com";

    /// alice (full, A), bob (full, B), carol (pin-only, A, no pin); default alice.
    fn config() -> Config {
        let mut c = Config::default();
        c.profiles.insert(
            name("alice"),
            ProfileConfig::new(A.into(), Some("a@e.com".into()), None),
        );
        c.profiles.insert(
            name("bob"),
            ProfileConfig::new(B.into(), Some("b@e.com".into()), None),
        );
        c.profiles
            .insert(name("carol"), ProfileConfig::new(A.into(), None, None));
        c.default_profile = Some(name("alice"));
        c
    }

    fn target(
        c: &Config,
        server: Option<&str>,
        profile: Option<&str>,
        o: GlobalOrigins,
    ) -> Result<CaTarget> {
        resolve_ca_target(c, server, profile, o)
    }

    #[test]
    fn target_no_selector_uses_default_profile_server() {
        let t = target(
            &config(),
            None,
            None,
            origins(ArgOrigin::Absent, ArgOrigin::Absent),
        )
        .expect("ok");
        assert_eq!(t.server.as_deref(), Some(A));
        assert!(t.notices.is_empty());
    }

    #[test]
    fn target_none_without_default_or_with_dangling_default() {
        let o = origins(ArgOrigin::Absent, ArgOrigin::Absent);
        let mut c = config();
        c.default_profile = None;
        assert_eq!(target(&c, None, None, o).expect("ok").server, None);
        c.default_profile = Some(name("ghost"));
        assert_eq!(target(&c, None, None, o).expect("ok").server, None);
    }

    #[test]
    fn target_profile_selects_full_and_pin_only_entries() {
        let flag = origins(ArgOrigin::Absent, ArgOrigin::Flag);
        let t = target(&config(), None, Some("bob"), flag).expect("full");
        assert_eq!(t.server.as_deref(), Some(B));
        let mut c = config();
        c.profiles.insert(
            name("pinned"),
            ProfileConfig::new(B.into(), None, Some("x".into())),
        );
        let t = target(&c, None, Some("pinned"), flag).expect("pin-only");
        assert_eq!(t.server.as_deref(), Some(B));
    }

    #[test]
    fn target_server_alone_ignores_default_profile() {
        let t = target(
            &config(),
            Some(B),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
        )
        .expect("ok");
        assert_eq!(t.server.as_deref(), Some(B));
    }

    #[test]
    fn target_invalid_server_fails_naming_its_source() {
        // Only the first-party prefix: the text after it is the `url` crate's.
        for (so, expected_prefix) in [
            (
                ArgOrigin::Env,
                "environment-variable server URL could not be parsed: ",
            ),
            (
                ArgOrigin::Flag,
                "flag-supplied server URL could not be parsed: ",
            ),
        ] {
            let err = target(
                &config(),
                Some("not a url"),
                None,
                origins(so, ArgOrigin::Absent),
            )
            .expect_err("invalid");
            assert!(
                matches!(err.current_context(), CliError::InvalidServerUrl(_)),
                "{:?}",
                err.current_context()
            );
            let msg = err.current_context().to_string();
            assert!(msg.starts_with(expected_prefix), "{msg}");
        }
    }

    #[test]
    fn unknown_profile_flag_fails_with_or_without_server() {
        for (server, so) in [(None, ArgOrigin::Absent), (Some(A), ArgOrigin::Flag)] {
            let err = target(&config(), server, Some("ci"), origins(so, ArgOrigin::Flag))
                .expect_err("unknown");
            assert!(matches!(
                err.current_context(),
                CliError::UnknownProfile { name, known }
                    if name == "ci" && known == "alice, bob, carol"
            ));
        }
    }

    #[test]
    fn server_wins_ignores_unknown_env_profile_with_notice() {
        let t = target(
            &config(),
            Some(A),
            Some("ci"),
            origins(ArgOrigin::Flag, ArgOrigin::Env),
        )
        .expect("ok");
        assert_eq!(t.server.as_deref(), Some(A));
        assert_eq!(
            t.notices,
            vec![
                "Notice: ignoring UPTRAKIT_PROFILE=ci: no stored profile has that name; using the --server target https://a.example.com."
                    .to_string()
            ]
        );
    }

    #[test]
    fn server_wins_also_ignores_malformed_env_profile() {
        let t = target(
            &config(),
            Some(A),
            Some("bad name!"),
            origins(ArgOrigin::Flag, ArgOrigin::Env),
        )
        .expect("ok");
        assert_eq!(t.server.as_deref(), Some(A));
        assert!(t.notices[0].contains("UPTRAKIT_PROFILE=bad name!"));
    }

    #[test]
    fn unknown_env_profile_fails_unless_server_is_a_flag() {
        for so in [ArgOrigin::Env, ArgOrigin::Absent] {
            let server = (so == ArgOrigin::Env).then_some(A);
            let err = target(&config(), server, Some("ci"), origins(so, ArgOrigin::Env))
                .expect_err("unknown");
            assert!(matches!(
                err.current_context(),
                CliError::UnknownProfile { name, .. } if name == "ci"
            ));
        }
    }

    #[test]
    fn malformed_profile_selection_fails_naming_its_source() {
        let cases = [
            (
                None,
                origins(ArgOrigin::Absent, ArgOrigin::Env),
                "invalid UPTRAKIT_PROFILE value: profile name must not contain whitespace",
            ),
            (
                Some(A),
                origins(ArgOrigin::Flag, ArgOrigin::Flag),
                "invalid --profile value: profile name must not contain whitespace",
            ),
        ];
        for (server, o, expected) in cases {
            let err = target(&config(), server, Some("bad name!"), o).expect_err("malformed");
            assert!(matches!(
                err.current_context(),
                CliError::InvalidProfileSelection(_)
            ));
            assert_eq!(err.current_context().to_string(), expected);
        }
    }

    #[test]
    fn disagreeing_selectors_abort_for_all_origin_combinations() {
        for (po, pl) in [
            (ArgOrigin::Flag, "--profile"),
            (ArgOrigin::Env, "UPTRAKIT_PROFILE"),
        ] {
            for (so, sl) in [
                (ArgOrigin::Flag, "--server"),
                (ArgOrigin::Env, "UPTRAKIT_SERVER"),
            ] {
                // With po = Env, a matching env profile name keeps selector force.
                let err = target(&config(), Some(B), Some("alice"), origins(so, po))
                    .expect_err("disagree");
                let CliError::CaSelectorConflict {
                    profile_source,
                    name,
                    profile_server,
                    server_source,
                    server,
                } = err.current_context()
                else {
                    panic!("expected CaSelectorConflict: {err:?}");
                };
                assert_eq!(profile_source, pl);
                assert_eq!(name, "alice");
                assert_eq!(profile_server, A);
                assert_eq!(server_source, sl);
                assert_eq!(server, B);
            }
        }
    }

    #[test]
    fn agreeing_selectors_proceed_for_all_origin_combinations() {
        for po in [ArgOrigin::Flag, ArgOrigin::Env] {
            for so in [ArgOrigin::Flag, ArgOrigin::Env] {
                // A non-canonical spelling of A normalizes to A and agrees.
                for raw in [A, "https://a.example.com:443/"] {
                    let t =
                        target(&config(), Some(raw), Some("alice"), origins(so, po)).expect("ok");
                    assert_eq!(t.server.as_deref(), Some(A), "{raw}");
                    assert!(t.notices.is_empty());
                }
            }
        }
    }

    #[test]
    fn rows_filter_by_server_and_report_each_pin() {
        let (p1, p2) = (pem(), pem());
        let mut c = config();
        c.profiles.get_mut(&name("alice")).expect("alice").ca_pem = Some(p1.clone());
        c.profiles.get_mut(&name("bob")).expect("bob").ca_pem = Some(p2.clone());
        // carol shares A with alice but has no pin.
        let out = ca_status_rows(&c, Some(A)).expect("rows");
        let names: Vec<&str> = out.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["alice", "carol"]);
        assert_eq!(
            out.rows[0].fingerprint,
            Some(pem_fingerprint(&p1).expect("fp"))
        );
        assert!(matches!(out.rows[0].state, CaPinState::Pinned));
        assert!(matches!(out.rows[1].state, CaPinState::SystemRoots));
        assert_eq!(out.rows[1].fingerprint, None);
        // no target lists everything
        let all = ca_status_rows(&c, None).expect("rows");
        assert_eq!(all.rows.len(), 3);
        assert_eq!(
            all.rows[1].fingerprint,
            Some(pem_fingerprint(&p2).expect("fp"))
        );
    }

    #[test]
    fn rows_unparseable_pin_fails_with_remediation() {
        // bob is not the default profile and lives on B: the remedy must
        // name B, not the default profile's server.
        let mut c = config();
        c.profiles.get_mut(&name("bob")).expect("bob").ca_pem = Some("garbage".into());
        let err = ca_status_rows(&c, Some(B)).expect_err("bad pin");
        let dbg = format!("{err:?}");
        assert!(
            dbg.contains(
                "stored CA PEM for profile 'bob' is unparseable; run 'uptrakit auth ca trust --server https://b.example.com' to re-establish"
            ),
            "{dbg}"
        );
    }

    #[test]
    fn human_rendering_rows_no_match_and_empty_store() {
        let p = pem();
        let mut c = config();
        c.profiles.get_mut(&name("alice")).expect("alice").ca_pem = Some(p.clone());
        let fp = pem_fingerprint(&p).expect("fp");
        let out = ca_status_rows(&c, Some(A)).expect("rows");
        assert_eq!(
            out.to_human_string(),
            format!("alice  {A}  {fp}\ncarol  {A}  system roots\n")
        );
        let none = ca_status_rows(&c, Some("https://z.example.com")).expect("rows");
        assert_eq!(
            none.to_human_string(),
            "No stored profile matches https://z.example.com; connections to it use system roots.\n"
        );
        let empty = ca_status_rows(&Config::default(), None).expect("rows");
        assert_eq!(empty.to_human_string(), "CA trust:    system roots\n");
    }

    #[test]
    fn structured_rows_shape_and_empty_array() {
        let p = pem();
        let mut c = config();
        c.profiles.get_mut(&name("alice")).expect("alice").ca_pem = Some(p.clone());
        let fp = pem_fingerprint(&p).expect("fp");
        let out = ca_status_rows(&c, Some(A)).expect("rows");
        assert_eq!(
            serde_json::to_value(&out).expect("json"),
            serde_json::json!([
                {"name": "alice", "server": A, "state": "pinned", "fingerprint": fp},
                {"name": "carol", "server": A, "state": "system_roots"},
            ])
        );
        for o in [
            ca_status_rows(&c, Some("https://z.example.com")).expect("rows"),
            ca_status_rows(&Config::default(), None).expect("rows"),
        ] {
            assert_eq!(serde_json::to_string(&o).expect("json"), "[]");
        }
    }

    async fn run(
        dirs: &AppDirs,
        server: Option<&str>,
        profile: Option<&str>,
        o: GlobalOrigins,
        format: OutputFormat,
    ) -> (Result<()>, Vec<u8>, Vec<u8>) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let r = run_ca_status(dirs, server, profile, o, format, &mut out, &mut err).await;
        (r, out, err)
    }

    async fn seed(dirs: &AppDirs, c: &Config) {
        save_config(dirs, c).await.expect("save");
    }

    fn alice_only() -> Config {
        let mut c = Config::default();
        c.profiles.insert(
            name("alice"),
            ProfileConfig::new(A.into(), Some("a@e.com".into()), None),
        );
        c
    }

    #[tokio::test(start_paused = true)]
    async fn run_server_wins_flag_proceeds_and_env_server_fails() {
        let (_c, _s, dirs) = temp_dirs();
        seed(&dirs, &alice_only()).await;
        let (r, out, err) = run(
            &dirs,
            Some(A),
            Some("ci"),
            origins(ArgOrigin::Flag, ArgOrigin::Env),
            OutputFormat::Json,
        )
        .await;
        r.expect("run 1 ok");
        let rows: serde_json::Value = serde_json::from_slice(&out).expect("stdout is exactly JSON");
        assert_eq!(rows[0]["name"], "alice");
        assert_eq!(rows.as_array().expect("array").len(), 1);
        let err = String::from_utf8(err).expect("utf8");
        assert!(err.contains("UPTRAKIT_PROFILE=ci"), "{err}");
        assert!(err.ends_with('\n'));

        let (r, out, err) = run(
            &dirs,
            Some(A),
            Some("ci"),
            origins(ArgOrigin::Env, ArgOrigin::Env),
            OutputFormat::Human,
        )
        .await;
        let e = r.expect_err("run 2 fails");
        assert!(matches!(
            e.current_context(),
            CliError::UnknownProfile { name, known } if name == "ci" && known == "alice"
        ));
        assert!(out.is_empty() && err.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn run_unknown_profile_flag_with_server_prints_no_rows() {
        let (_c, _s, dirs) = temp_dirs();
        seed(&dirs, &alice_only()).await;
        let (r, out, _err) = run(
            &dirs,
            Some(A),
            Some("ci"),
            origins(ArgOrigin::Flag, ArgOrigin::Flag),
            OutputFormat::Human,
        )
        .await;
        let e = r.expect_err("fails");
        assert!(matches!(
            e.current_context(),
            CliError::UnknownProfile { name, known } if name == "ci" && known == "alice"
        ));
        assert!(out.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn run_disagreeing_selectors_fail_and_agreeing_report() {
        let (_c, _s, dirs) = temp_dirs();
        let mut c = alice_only();
        c.profiles
            .insert(name("bob"), ProfileConfig::new(B.into(), None, None));
        seed(&dirs, &c).await;
        let o = origins(ArgOrigin::Flag, ArgOrigin::Flag);
        let (r, out, _) = run(&dirs, Some(B), Some("alice"), o, OutputFormat::Human).await;
        let msg = format!("{}", r.expect_err("disagree"));
        for needle in ["--profile", "--server", A, B] {
            assert!(msg.contains(needle), "{msg}");
        }
        assert!(out.is_empty());
        let (r, out, _) = run(&dirs, Some(A), Some("alice"), o, OutputFormat::Human).await;
        r.expect("agree");
        assert_eq!(
            String::from_utf8(out).expect("utf8"),
            format!("alice  {A}  system roots\n")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn run_divergent_pins_reported_per_profile_as_json() {
        let (_c, _s, dirs) = temp_dirs();
        let (p1, p2) = (pem(), pem());
        let mut c = Config::default();
        c.profiles.insert(
            name("alice"),
            ProfileConfig::new(A.into(), Some("a@e.com".into()), Some(p1.clone())),
        );
        c.profiles.insert(
            name("bob"),
            ProfileConfig::new(A.into(), Some("b@e.com".into()), Some(p2.clone())),
        );
        seed(&dirs, &c).await;
        let (r, out, _) = run(
            &dirs,
            Some(A),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
            OutputFormat::Json,
        )
        .await;
        r.expect("ok");
        let (f1, f2) = (
            pem_fingerprint(&p1).expect("fp"),
            pem_fingerprint(&p2).expect("fp"),
        );
        assert_ne!(f1, f2);
        let got: serde_json::Value = serde_json::from_slice(&out).expect("json");
        assert_eq!(
            got,
            serde_json::json!([
                {"name": "alice", "server": A, "state": "pinned", "fingerprint": f1},
                {"name": "bob", "server": A, "state": "pinned", "fingerprint": f2},
            ])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn run_no_match_and_empty_store_emit_empty_json_array() {
        let (_c, _s, dirs) = temp_dirs();
        let (r, out, _) = run(
            &dirs,
            None,
            None,
            origins(ArgOrigin::Absent, ArgOrigin::Absent),
            OutputFormat::Json,
        )
        .await;
        r.expect("empty store ok");
        assert_eq!(out, b"[]\n");
        seed(&dirs, &alice_only()).await;
        let (r, out, _) = run(
            &dirs,
            Some("https://z.example.com"),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
            OutputFormat::Json,
        )
        .await;
        r.expect("no match ok");
        assert_eq!(out, b"[]\n");
    }

    #[tokio::test(start_paused = true)]
    async fn run_server_wins_notice_precedes_report_failure() {
        let (_c, _s, dirs) = temp_dirs();
        let mut c = alice_only();
        c.profiles.get_mut(&name("alice")).expect("alice").ca_pem = Some("garbage".into());
        seed(&dirs, &c).await;
        let (r, out, err) = run(
            &dirs,
            Some(A),
            Some("ci"),
            origins(ArgOrigin::Flag, ArgOrigin::Env),
            OutputFormat::Json,
        )
        .await;
        assert!(r.is_err());
        assert!(out.is_empty());
        assert!(
            String::from_utf8(err)
                .expect("utf8")
                .contains("UPTRAKIT_PROFILE=ci")
        );
    }
}

#[cfg(test)]
mod ca_write_tests {
    use super::*;
    use crate::store::{StoreError, upsert_profile};
    use httpmock::prelude::*;

    fn temp_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve AppDirs");
        (config_dir, state_dir, dirs)
    }

    fn make_pem() -> String {
        let key_pair =
            rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("key pair");
        rcgen::CertificateParams::default()
            .self_signed(&key_pair)
            .expect("self-signed cert")
            .pem()
    }

    fn origins(server: ArgOrigin, profile: ArgOrigin) -> GlobalOrigins {
        GlobalOrigins {
            server,
            token: ArgOrigin::Absent,
            profile,
        }
    }

    fn name(s: &str) -> ProfileName {
        s.parse().expect("valid name")
    }

    fn full(server: &str, pem: Option<&str>) -> ProfileConfig {
        ProfileConfig::new(
            server.to_string(),
            Some("u@e.com".to_string()),
            pem.map(str::to_string),
        )
    }

    fn pin_only(server: &str, pem: &str) -> ProfileConfig {
        ProfileConfig::new(server.to_string(), None, Some(pem.to_string()))
    }

    fn serve_ca<'a>(server: &'a MockServer, pem: &str) -> httpmock::Mock<'a> {
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(200).body(pem);
        })
    }

    async fn seed(dirs: &AppDirs, config: &Config) {
        save_config(dirs, config).await.expect("save");
    }

    async fn config_text(dirs: &AppDirs) -> String {
        std::fs::read_to_string(dirs.config_path("config.json").expect("path")).expect("read")
    }

    fn lines(err: Vec<u8>) -> String {
        String::from_utf8(err).expect("utf8")
    }

    const A: &str = "https://a.example.com";

    // Plain `#[tokio::test]`: the CA fetch is a live reqwest round-trip that a
    // paused clock would break (see `login_seeding_tests`).
    #[tokio::test]
    async fn trust_rotates_every_matching_profile_and_leaves_other_servers_alone() {
        let (_c, _s, dirs) = temp_dirs();
        let old = make_pem();
        let new = make_pem();
        let fp = pem_fingerprint(&new).expect("fingerprint");
        let mock = MockServer::start_async().await;
        let ca = serve_ca(&mock, &new);
        let base = mock.base_url();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("alice"), full(&base, Some(&old)));
        config.profiles.insert(name("bob"), full(&base, Some(&old)));
        config
            .profiles
            .insert(name("a.example.com"), pin_only(&base, &old));
        config
            .profiles
            .insert(name("carol"), full("https://c.example.com", Some("PEM-C")));
        config.default_profile = Some(name("carol"));
        seed(&dirs, &config).await;

        let mut err = Vec::new();
        run_ca_trust(
            &dirs,
            Some(&base),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
            Some(fp),
            &mut err,
        )
        .await
        .expect("trust");

        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(loaded.profiles.len(), 4, "no new config key");
        for key in ["alice", "bob", "a.example.com"] {
            assert_eq!(
                loaded.profiles[&name(key)].ca_pem.as_deref(),
                Some(new.as_str()),
                "{key}"
            );
        }
        assert_eq!(loaded.profiles[&name("a.example.com")].email, None);
        assert_eq!(
            loaded.profiles[&name("carol")].ca_pem.as_deref(),
            Some("PEM-C")
        );
        assert_eq!(loaded.default_profile, Some(name("carol")));
        let text = lines(err);
        assert!(
            text.ends_with(&format!(
                "Controller CA trusted and stored for 3 profile(s) on {base}: a.example.com, alice, bob.\n"
            )),
            "{text}"
        );
        assert_eq!(ca.calls(), 1);
    }

    #[tokio::test]
    async fn trust_for_a_non_default_server_never_touches_the_default_profile_pin() {
        let (_c, _s, dirs) = temp_dirs();
        let new = make_pem();
        let fp = pem_fingerprint(&new).expect("fingerprint");
        let mock = MockServer::start_async().await;
        serve_ca(&mock, &new);
        let base = mock.base_url();
        let mut config = Config::default();
        config.profiles.insert(
            name("main"),
            full("https://main.example.com", Some("PEM-M")),
        );
        config.default_profile = Some(name("main"));
        seed(&dirs, &config).await;

        let mut err = Vec::new();
        run_ca_trust(
            &dirs,
            Some(&base),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
            Some(fp),
            &mut err,
        )
        .await
        .expect("trust");
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(
            loaded.profiles[&name("main")].ca_pem.as_deref(),
            Some("PEM-M")
        );
        assert_eq!(loaded.profiles.len(), 2);
        let created = loaded
            .profiles
            .iter()
            .find(|(k, _)| k.as_str() != "main")
            .expect("pin-only entry");
        assert_eq!(created.1.server, base);
        assert_eq!(created.1.email, None);
        assert_eq!(created.1.ca_pem.as_deref(), Some(new.as_str()));
        assert!(lines(err).ends_with(&format!(
            "Controller CA trusted and stored as pin-only entry '{}' for {base}.\n",
            created.0
        )));
    }

    #[tokio::test]
    async fn trust_without_tofu_and_no_match_fails_before_any_fetch() {
        let (_c, _s, dirs) = temp_dirs();
        let new = make_pem();
        let mock = MockServer::start_async().await;
        let ca = serve_ca(&mock, &new);
        let base = mock.base_url();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("carol"), full("https://c.example.com", Some("PEM-C")));
        config.default_profile = Some(name("carol"));
        seed(&dirs, &config).await;
        let before = config_text(&dirs).await;

        let mut err = Vec::new();
        let e = run_ca_trust(
            &dirs,
            Some(&base),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
            None,
            &mut err,
        )
        .await
        .expect_err("no match");
        assert!(
            matches!(
                e.current_context(),
                CliError::NoCaPinToRotate { server } if *server == base
            ),
            "{e:?}"
        );
        assert_eq!(ca.calls(), 0, "no CA fetch");
        assert_eq!(config_text(&dirs).await, before);
        assert!(err.is_empty());
    }

    #[tokio::test]
    async fn trust_with_tofu_on_an_empty_store_bootstraps_a_pin_only_entry() {
        let (_c, _s, dirs) = temp_dirs();
        let new = make_pem();
        let fp = pem_fingerprint(&new).expect("fingerprint");
        let mock = MockServer::start_async().await;
        // The upper-case sub-path checks that the server path and its case reach the CA fetch unchanged.
        let ca = mock.mock(|when, then| {
            when.method(GET).path("/Sub/api/v1/pki/ca.crt");
            then.status(200).body(&new);
        });
        let base = format!("{}/Sub", mock.base_url());

        let mut err = Vec::new();
        run_ca_trust(
            &dirs,
            Some(&base),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
            Some(fp),
            &mut err,
        )
        .await
        .expect("trust");
        assert_eq!(ca.calls(), 1, "one CA fetch on the sub-path");
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(loaded.profiles.len(), 1);
        let (key, entry) = loaded.profiles.iter().next().expect("entry");
        assert_eq!(entry.server, base);
        assert_eq!(entry.email, None);
        assert_eq!(entry.ca_pem.as_deref(), Some(new.as_str()));
        assert_eq!(loaded.default_profile, None);
        assert_eq!(
            lines(err),
            format!("Controller CA trusted and stored as pin-only entry '{key}' for {base}.\n")
        );
    }

    #[tokio::test]
    async fn trust_race_login_between_load_and_lock_rotates_instead_of_creating_pin_only() {
        let (_c, _s, dirs) = temp_dirs();
        let new = make_pem();
        let fp = pem_fingerprint(&new).expect("fingerprint");
        let mock = MockServer::start_async().await;
        serve_ca(&mock, &new);
        let base = mock.base_url();

        let (config, target) = load_ca_target(
            &dirs,
            Some(&base),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
        )
        .await
        .expect("target");
        let staged = stage_ca_trust(&config, target.server, Some(fp))
            .await
            .expect("stage");
        // A login lands between the load and the lock.
        upsert_profile(
            &dirs,
            name("alice"),
            full(&base, None),
            Some(ProfileCredential::new(SecretString::new("tok"))),
            false,
        )
        .await
        .expect("login");

        let lines_out = commit_ca_trust(&dirs, staged).await.expect("commit");
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(loaded.profiles.len(), 1, "no pin-only entry beside alice");
        assert_eq!(
            loaded.profiles[&name("alice")].ca_pem.as_deref(),
            Some(new.as_str())
        );
        assert_eq!(
            lines_out,
            vec![format!(
                "Controller CA trusted and stored for 1 profile(s) on {base}: alice."
            )]
        );
    }

    #[tokio::test]
    async fn trust_race_remove_between_stage_and_lock_creates_pin_only_with_confirmed_pin() {
        let (_c, _s, dirs) = temp_dirs();
        let new = make_pem();
        let fp = pem_fingerprint(&new).expect("fingerprint");
        let mock = MockServer::start_async().await;
        serve_ca(&mock, &new);
        let base = mock.base_url();
        let mut config = Config::default();
        config.profiles.insert(name("alice"), full(&base, None));
        seed(&dirs, &config).await;

        let (loaded, target) = load_ca_target(
            &dirs,
            Some(&base),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
        )
        .await
        .expect("target");
        let staged = stage_ca_trust(&loaded, target.server, Some(fp))
            .await
            .expect("stage");
        seed(&dirs, &Config::default()).await;

        let out = commit_ca_trust(&dirs, staged).await.expect("commit");
        let after = load_config(&dirs).await.expect("load");
        assert!(!after.profiles.contains_key(&name("alice")));
        assert_eq!(after.profiles.len(), 1);
        let (key, entry) = after.profiles.iter().next().expect("entry");
        assert_eq!(entry.email, None);
        assert_eq!(entry.ca_pem.as_deref(), Some(new.as_str()));
        assert_eq!(
            out,
            vec![format!(
                "Controller CA trusted and stored as pin-only entry '{key}' for {base}."
            )]
        );
    }

    // No fetch: a commit on a hand-built stage is the path a no-`--tofu`
    // rotation takes after its confirmation ceremony.
    #[tokio::test(start_paused = true)]
    async fn trust_commit_without_tofu_after_remove_keeps_the_confirmed_pin() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config.profiles.insert(name("alice"), full(A, None));
        seed(&dirs, &config).await;
        let (loaded, target) = load_ca_target(
            &dirs,
            Some(A),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
        )
        .await
        .expect("target");
        assert_eq!(loaded.profiles.len(), 1);
        assert_eq!(target.server.as_deref(), Some(A));
        // Concurrent `auth remove alice` (plain delete of an unpinned entry).
        seed(&dirs, &Config::default()).await;

        let out = commit_ca_trust(
            &dirs,
            StagedCaTrust {
                server: A.to_string(),
                pem: "PEM-NEW".to_string(),
            },
        )
        .await
        .expect("commit");
        let after = load_config(&dirs).await.expect("load");
        assert_eq!(after.profiles.len(), 1);
        let entry = &after.profiles[&name("a.example.com")];
        assert_eq!(entry.server, A);
        assert_eq!(entry.email, None);
        assert_eq!(entry.ca_pem.as_deref(), Some("PEM-NEW"));
        assert_eq!(
            out,
            vec![format!(
                "Controller CA trusted and stored as pin-only entry 'a.example.com' for {A}."
            )]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn trust_and_forget_without_a_target_fail_typed() {
        let config = Config::default();
        let e = stage_ca_trust(&config, None, Some("sha256:x".into()))
            .await
            .expect_err("no target");
        assert!(
            matches!(e.current_context(), CliError::NoCaTrustTarget),
            "{e:?}"
        );
        let e = stage_ca_forget(&config, None).expect_err("no target");
        assert!(
            matches!(e.current_context(), CliError::NoCaForgetTarget),
            "{e:?}"
        );
    }

    #[tokio::test]
    async fn trust_server_wins_notice_survives_a_later_failure() {
        let (_c, _s, dirs) = temp_dirs();
        let mut err = Vec::new();
        let e = run_ca_trust(
            &dirs,
            Some(A),
            Some("ci"),
            origins(ArgOrigin::Flag, ArgOrigin::Env),
            None,
            &mut err,
        )
        .await
        .expect_err("no match, no tofu");
        assert!(
            matches!(
                e.current_context(),
                CliError::NoCaPinToRotate { server } if server == A
            ),
            "{e:?}"
        );
        let text = lines(err);
        assert!(
            text.contains("UPTRAKIT_PROFILE=ci") && text.contains(A),
            "{text}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn forget_clears_every_match_deletes_pin_only_and_reports_names() {
        let (_c, _s, dirs) = temp_dirs();
        let ctl = "https://ctl.example.com";
        let mut config = Config::default();
        config
            .profiles
            .insert(name("alice"), full(ctl, Some("PEM-C")));
        config
            .profiles
            .insert(name("bob"), full(ctl, Some("PEM-C")));
        config
            .profiles
            .insert(name("ctl.example.com"), pin_only(ctl, "PEM-C"));
        config
            .profiles
            .insert(name("carol"), full("https://c.example.com", Some("PEM-K")));
        config.default_profile = Some(name("carol"));
        seed(&dirs, &config).await;

        let mut err = Vec::new();
        run_ca_forget(
            &dirs,
            Some(ctl),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
            &mut err,
        )
        .await
        .expect("forget");
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(loaded.profiles[&name("alice")].ca_pem, None);
        assert_eq!(loaded.profiles[&name("bob")].ca_pem, None);
        assert!(!loaded.profiles.contains_key(&name("ctl.example.com")));
        assert_eq!(
            loaded.profiles[&name("carol")].ca_pem.as_deref(),
            Some("PEM-K")
        );
        assert_eq!(loaded.default_profile, Some(name("carol")));
        assert_eq!(
            lines(err),
            "Stored CA trust removed for https://ctl.example.com (cleared: alice, bob; \
             pin-only entries deleted: ctl.example.com). System roots will be used for \
             future connections to it.\n"
        );
    }

    #[test]
    fn stage_ca_forget_ignores_unpinned_full_profiles_of_the_server() {
        let mut config = Config::default();
        config.profiles.insert(name("alice"), full(A, None));
        config
            .profiles
            .insert(name("carol"), full("https://c.example.com", Some("PEM-K")));
        let e = stage_ca_forget(&config, Some(A.to_string())).expect_err("nothing to forget");
        assert!(matches!(
            e.current_context(),
            CliError::Store(StoreError::NothingToForget { server }) if server == A
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn forget_lists_none_when_a_group_is_empty() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config.profiles.insert(name("alice"), full(A, Some("PEM")));
        seed(&dirs, &config).await;
        let out = commit_ca_forget(&dirs, A.to_string())
            .await
            .expect("forget");
        assert_eq!(
            out,
            vec![
                "Stored CA trust removed for https://a.example.com (cleared: alice; pin-only \
                 entries deleted: none). System roots will be used for future connections to it."
                    .to_string()
            ]
        );
        let mut config = Config::default();
        config.profiles.insert(name("zed"), pin_only(A, "PEM"));
        seed(&dirs, &config).await;
        let out = commit_ca_forget(&dirs, A.to_string())
            .await
            .expect("forget");
        assert_eq!(
            out,
            vec![
                "Stored CA trust removed for https://a.example.com (cleared: none; pin-only \
                 entries deleted: zed). System roots will be used for future connections to it."
                    .to_string()
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn forget_on_unpinned_full_profiles_fails_with_nothing_to_forget() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config.profiles.insert(name("alice"), full(A, None));
        seed(&dirs, &config).await;
        let before = config_text(&dirs).await;
        let mut err = Vec::new();
        let e = run_ca_forget(
            &dirs,
            Some(A),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
            &mut err,
        )
        .await
        .expect_err("nothing to forget");
        assert!(matches!(
            e.current_context(),
            CliError::Store(StoreError::NothingToForget { server }) if server == A
        ));
        assert!(err.is_empty());
        assert_eq!(config_text(&dirs).await, before);
    }

    /// The CA fetch of `ca trust` runs before the store lock: while the fetch
    /// is in flight, another invocation can take the exclusive lock. Plain
    /// `#[tokio::test]`: the fetch is a live reqwest round-trip that a paused
    /// clock would break. The mock delays its answer by half a second, so the
    /// check runs while the fetch waits; the mock counts the request before
    /// the delay.
    #[tokio::test]
    async fn trust_holds_no_store_lock_while_the_ca_fetch_is_in_flight() {
        let (_c, _s, dirs) = temp_dirs();
        let old = make_pem();
        let new = make_pem();
        let fp = pem_fingerprint(&new).expect("fingerprint");
        let mock = MockServer::start_async().await;
        let ca = mock.mock(|when, then| {
            when.method(GET).path("/api/v1/pki/ca.crt");
            then.status(reqwest::StatusCode::OK.as_u16())
                .delay(std::time::Duration::from_millis(500))
                .body(new.as_str());
        });
        let base = mock.base_url();
        let mut config = Config::default();
        config
            .profiles
            .insert(name("alice"), full(&base, Some(&old)));
        seed(&dirs, &config).await;

        let lock_path = dirs
            .config_path(crate::store::LOCK_FILE_NAME)
            .expect("lock path");
        let other = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .expect("open lock file");

        let mut err = Vec::new();
        {
            let mut trust = std::pin::pin!(run_ca_trust(
                &dirs,
                Some(&base),
                None,
                origins(ArgOrigin::Flag, ArgOrigin::Absent),
                Some(fp),
                &mut err,
            ));
            while ca.calls_async().await == 0 {
                tokio::select! {
                    biased;
                    res = trust.as_mut() => panic!("the trust ended before the check: {res:?}"),
                    () = tokio::task::yield_now() => {}
                }
            }
            other
                .try_lock()
                .expect("no store lock is held while the CA fetch is in flight");
            other.unlock().expect("release the lock");
            trust.await.expect("trust");
        }
        let loaded = load_config(&dirs).await.expect("load");
        assert_eq!(
            loaded.profiles[&name("alice")].ca_pem.as_deref(),
            Some(new.as_str())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn forget_race_emptied_match_set_fails_typed_and_prints_no_success_line() {
        let (_c, _s, dirs) = temp_dirs();
        let mut config = Config::default();
        config.profiles.insert(name("alice"), full(A, Some("PEM")));
        seed(&dirs, &config).await;

        // A shared holder blocks the exclusive lock of the write, but not the
        // shared load before it.
        let lock_path = dirs
            .config_path(crate::store::LOCK_FILE_NAME)
            .expect("lock path");
        let holder = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .expect("open lock file");
        holder.lock_shared().expect("hold the shared lock");

        let mut err = Vec::new();
        let before;
        let e = {
            let mut forget = std::pin::pin!(run_ca_forget(
                &dirs,
                Some(A),
                None,
                origins(ArgOrigin::Flag, ArgOrigin::Absent),
                &mut err,
            ));
            assert!(
                tokio::time::timeout(crate::store::LOCK_RETRY_INTERVAL * 5, forget.as_mut())
                    .await
                    .is_err(),
                "the forget must wait for the store lock"
            );

            // Every entry for the server disappears before the lock.
            let mut other = Config::default();
            other
                .profiles
                .insert(name("carol"), full("https://c.example.com", Some("PEM-K")));
            seed(&dirs, &other).await;
            before = config_text(&dirs).await;
            drop(holder);

            forget.await.expect_err("emptied set")
        };
        assert!(matches!(
            e.current_context(),
            CliError::Store(StoreError::NothingToForget { server }) if server == A
        ));
        let text = lines(err);
        assert!(!text.contains("Stored CA trust removed"), "{text}");
        assert_eq!(config_text(&dirs).await, before);
    }

    #[tokio::test(start_paused = true)]
    async fn forget_server_wins_notice_survives_the_nothing_to_forget_failure() {
        let (_c, _s, dirs) = temp_dirs();
        let mut err = Vec::new();
        let e = run_ca_forget(
            &dirs,
            Some(A),
            Some("ci"),
            origins(ArgOrigin::Flag, ArgOrigin::Env),
            &mut err,
        )
        .await
        .expect_err("nothing to forget");
        assert!(matches!(
            e.current_context(),
            CliError::Store(StoreError::NothingToForget { .. })
        ));
        let text = lines(err);
        assert!(text.contains("UPTRAKIT_PROFILE=ci"), "{text}");
        assert!(!text.contains("Stored CA trust removed"), "{text}");
    }
}

/// Two Controllers can share one host at different subpaths. Each server match
/// of the auth commands must compare the full server URL, not the host only.
#[cfg(test)]
mod subpath_server_tests {
    use super::*;
    use crate::store::StoreError;

    const SUB_A: &str = "https://h.example.com/a";
    const SUB_B: &str = "https://h.example.com/b";
    const EMAIL: &str = "alice@example.com";

    fn name(s: &str) -> ProfileName {
        s.parse().expect("valid profile name")
    }

    fn derived_name() -> ProfileName {
        derive_default_profile_name(EMAIL, "h.example.com", None)
    }

    /// One entry on `SUB_A`, and none on `SUB_B`.
    fn only_a(key: &ProfileName, email: Option<&str>) -> Config {
        let mut config = Config::default();
        config.profiles.insert(
            key.clone(),
            ProfileConfig::new(
                SUB_A.to_string(),
                email.map(str::to_string),
                Some("PEM-A".to_string()),
            ),
        );
        config
    }

    fn flags() -> GlobalOrigins {
        GlobalOrigins {
            server: ArgOrigin::Flag,
            token: ArgOrigin::Absent,
            profile: ArgOrigin::Flag,
        }
    }

    #[test]
    fn a_pin_of_another_subpath_is_no_candidate() {
        let config = only_a(&name("work"), Some(EMAIL));
        let pin = crate::client::server_scoped_pin(&config, SUB_B).expect("no disagreement");
        assert_eq!(pin, None);
    }

    #[test]
    fn a_login_target_on_another_subpath_fails_the_server_check() {
        let key = name("work");
        let config = only_a(&key, Some(EMAIL));
        let err = check_login_target_server_match(Some(&key), &config, SUB_B, Some(SUB_B), flags())
            .expect_err("the stored server differs");
        let msg = err.to_string();
        assert!(msg.contains(SUB_A) && msg.contains(SUB_B), "{msg}");
    }

    #[test]
    fn the_same_email_on_another_subpath_is_another_identity() {
        let config = only_a(&name("work"), Some(EMAIL));
        assert_eq!(find_identity_at_server(&config, SUB_B, EMAIL), None);
        assert_eq!(
            find_identity_at_server(&config, SUB_A, EMAIL),
            Some(name("work"))
        );
    }

    /// A login never writes to an entry of another subpath: not to a full
    /// profile or a pin-only entry, and not for an explicit or a derived name.
    #[test]
    fn a_login_never_writes_to_an_entry_of_another_subpath() {
        for (key, explicit) in [(name("work"), true), (derived_name(), false)] {
            for email in [Some(EMAIL), None] {
                let config = only_a(&key, email);
                let target = explicit.then_some(&key);
                let result = determine_login_write_target(&config, target, EMAIL, SUB_B);
                assert!(result.is_err(), "key={key} email={email:?}: {result:?}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_login_keeps_the_pin_only_entry_of_another_subpath() {
        let config_dir = tempfile::tempdir().expect("config dir");
        let state_dir = tempfile::tempdir().expect("state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve dirs");
        let pin_only = name("h.example.com");
        save_config(&dirs, &only_a(&pin_only, None))
            .await
            .expect("seed config");

        write_login_result(
            &dirs,
            SUB_B,
            None,
            EMAIL,
            LoginPins {
                candidate: None,
                resolved: None,
            },
            SecretString::new("tok"),
            &mut |_| {},
        )
        .await
        .expect("write must succeed");

        let config = load_config(&dirs).await.expect("load config");
        let kept = config.profiles.get(&pin_only).expect("entry is kept");
        assert_eq!(kept.server, SUB_A);
        assert_eq!(kept.ca_pem.as_deref(), Some("PEM-A"));
        assert_eq!(config.profiles[&derived_name()].server, SUB_B);
    }

    #[tokio::test]
    async fn ca_trust_without_tofu_finds_no_pin_on_another_subpath() {
        let config = only_a(&name("work"), Some(EMAIL));
        let err = stage_ca_trust(&config, Some(SUB_B.to_string()), None)
            .await
            .expect_err("no entry matches");
        assert!(
            matches!(
                err.current_context(),
                CliError::NoCaPinToRotate { server } if server == SUB_B
            ),
            "{err:?}"
        );
    }

    #[test]
    fn ca_selectors_on_two_subpaths_disagree() {
        let config = only_a(&name("work"), Some(EMAIL));
        let err = resolve_ca_target(&config, Some(SUB_B), Some("work"), flags())
            .expect_err("the selectors name two servers");
        assert!(
            matches!(err.current_context(), CliError::CaSelectorConflict { .. }),
            "{err:?}"
        );
    }

    #[test]
    fn ca_status_shows_no_row_of_another_subpath() {
        let config = only_a(&name("work"), Some(EMAIL));
        let output = ca_status_rows(&config, Some(SUB_B)).expect("rows");
        assert!(output.rows.is_empty());
    }

    #[test]
    fn ca_forget_finds_nothing_on_another_subpath() {
        let config = only_a(&name("work"), Some(EMAIL));
        let err = stage_ca_forget(&config, Some(SUB_B.to_string())).expect_err("no entry matches");
        assert!(
            matches!(
                err.current_context(),
                CliError::Store(StoreError::NothingToForget { server }) if server == SUB_B
            ),
            "{err:?}"
        );
    }
}

#[cfg(test)]
mod credential_and_trust_selection_tests {
    use super::*;
    use crate::store::{ProfileCredential, save_credentials};
    use httpmock::prelude::*;

    fn name(s: &str) -> ProfileName {
        s.parse().expect("valid profile name")
    }

    fn origins(server: ArgOrigin, profile: ArgOrigin) -> GlobalOrigins {
        GlobalOrigins {
            server,
            token: ArgOrigin::Absent,
            profile,
        }
    }

    fn temp_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("config dir");
        let state_dir = tempfile::tempdir().expect("state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve dirs");
        (config_dir, state_dir, dirs)
    }

    /// Two full profiles on `server`: `alice`, which is the default, and
    /// `bob`. The token of each one is `tok-<name>`.
    async fn seed_alice_and_bob(dirs: &AppDirs, server: &str, pins: [Option<&str>; 2]) {
        let mut config = Config::default();
        let mut credentials = Credentials::default();
        for (key, pin) in ["alice", "bob"].into_iter().zip(pins) {
            config.profiles.insert(
                name(key),
                ProfileConfig::new(
                    server.to_string(),
                    Some(format!("{key}@example.com")),
                    pin.map(str::to_string),
                ),
            );
            credentials.tokens.insert(
                name(key),
                ProfileCredential::new(SecretString::new(format!("tok-{key}"))),
            );
        }
        config.default_profile = Some(name("alice"));
        save_config(dirs, &config).await.expect("seed config");
        save_credentials(dirs, &credentials)
            .await
            .expect("seed credentials");
    }

    // Not start_paused: a login that ignores the disagreement sends a real
    // request to the MockServer, and the test must see that request.
    #[tokio::test]
    async fn login_aborts_on_disagreeing_pins_before_any_request() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = MockServer::start_async().await;
        let any_request = server.mock(|when, _then| {
            when.any_request();
        });
        seed_alice_and_bob(&dirs, &server.base_url(), [Some("PEM-A"), Some("PEM-B")]).await;

        let err = login(
            &dirs,
            Some(&server.base_url()),
            None,
            origins(ArgOrigin::Flag, ArgOrigin::Absent),
            false,
            None,
        )
        .await
        .expect_err("the stored pins disagree");
        assert!(
            matches!(err.current_context(), CliError::CaPinDisagreement { names, .. }
                if names.contains("alice") && names.contains("bob")),
            "{err:?}"
        );
        any_request.assert_calls(0);
    }

    /// Two pins that disagree can land between the grant and the write. The
    /// run found no pin, so a dropped disagreement would look unchanged.
    #[tokio::test(start_paused = true)]
    async fn login_write_aborts_on_pins_that_disagree_after_the_grant() {
        const SERVER: &str = "https://ctrl.example.com";
        let (_cfg, _state, dirs) = temp_dirs();
        seed_alice_and_bob(&dirs, SERVER, [Some("PEM-A"), Some("PEM-B")]).await;

        let err = write_login_result(
            &dirs,
            SERVER,
            None,
            "carol@example.com",
            LoginPins {
                candidate: None,
                resolved: None,
            },
            SecretString::new("tok-carol"),
            &mut |_| {},
        )
        .await
        .expect_err("the stored pins disagree");
        assert!(
            matches!(err.current_context(), CliError::CaPinDisagreement { .. }),
            "{err:?}"
        );
        let config = load_config(&dirs).await.expect("load config");
        let credentials = load_credentials(&dirs).await.expect("load credentials");
        assert_eq!(config.profiles.len(), 2);
        assert_eq!(credentials.tokens.len(), 2);
    }

    #[tokio::test]
    async fn token_create_and_revoke_send_the_token_of_the_selected_profile() {
        let (_cfg, _state, dirs) = temp_dirs();
        let server = MockServer::start_async().await;
        let id = Uuid::nil();
        let create = server.mock(|when, then| {
            when.method(POST)
                .path("/api/v1/auth/api-tokens")
                .header("Authorization", "Bearer tok-bob");
            then.json_body(serde_json::json!({
                "id": id,
                "token": "new-token",
                "created_at": "2026-01-01T00:00:00Z",
            }));
        });
        let revoke = server.mock(|when, then| {
            when.method(DELETE)
                .path(format!("/api/v1/auth/api-tokens/{id}"))
                .header("Authorization", "Bearer tok-bob");
            then.body("");
        });
        seed_alice_and_bob(&dirs, &server.base_url(), [None, None]).await;

        let select_bob = || ProfileSelection {
            profile: Some("bob"),
            origins: origins(ArgOrigin::Absent, ArgOrigin::Flag),
        };
        token_create(&dirs, "ci", None, None, select_bob(), false, None)
            .await
            .expect("create with the token of bob");
        token_revoke(&dirs, &id, None, None, select_bob(), false, None)
            .await
            .expect("revoke with the token of bob");
        create.assert_calls(1);
        revoke.assert_calls(1);
    }
}
