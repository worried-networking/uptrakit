use rootcause::prelude::*;
use uptrakit_shared_macros::impl_report_conversion;

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error("HTTP request failed: {0}")]
    Http(#[from] uptrakit_openapi_client::ReqwestError),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("API error ({status}): {message}")]
    Api {
        status: uptrakit_openapi_client::StatusCode,
        message: String,
    },

    #[error("Not logged in. Run `uptrakit auth login` first.")]
    NotLoggedIn,

    #[error(
        "--token and --profile cannot both be set ({token_source} conflicts with {profile_source}); \
         drop one, or `unset` the corresponding environment variable"
    )]
    TokenProfileConflict {
        token_source: String,
        profile_source: String,
    },

    #[error("unknown profile '{name}'; stored profiles: {known}")]
    UnknownProfile { name: String, known: String },

    /// `--server` (flag or env) was combined with a stored profile, either
    /// selected or the default. `remedy` removes the server for its source.
    #[error(
        "--server cannot be combined with a profile selection ({server_source} conflicts with \
         {profile_source}); {remedy}, or use a raw --token with that server"
    )]
    ProfileServerConflict {
        server_source: String,
        profile_source: String,
        remedy: String,
    },

    /// Stored profiles for one server hold different CA pins, so no pin can be
    /// chosen for it.
    #[error(
        "multiple stored profiles for server '{server}' disagree on CA pin: {names}; resolve the \
         conflict with `uptrakit auth ca trust --server {server}` or `uptrakit auth remove`"
    )]
    CaPinDisagreement { server: String, names: String },

    /// The profile and server selectors of an `auth ca` command name different
    /// servers.
    #[error(
        "{profile_source} selects profile '{name}' on server '{profile_server}', but \
         {server_source} selects server '{server}'; drop one selector or make both name the same \
         server"
    )]
    CaSelectorConflict {
        profile_source: String,
        name: String,
        profile_server: String,
        server_source: String,
        server: String,
    },

    /// `auth ca trust` has no selector and no default profile.
    #[error("no server URL configured; run 'uptrakit auth login' first or supply --server")]
    NoCaTrustTarget,

    /// `auth ca forget` has no selector and no default profile.
    #[error(
        "no CA trust target; supply --server <url> (or --profile <name>) to choose which server's \
         CA trust to forget"
    )]
    NoCaForgetTarget,

    /// `auth ca trust` without `--tofu` found no stored entry for the server.
    #[error(
        "no stored profile matches server '{server}', so there is no CA pin to rotate; pass \
         --tofu (or --tofu=<fingerprint>) to establish first-contact trust"
    )]
    NoCaPinToRotate { server: String },

    /// A server URL from a flag, the environment, a prompt or discovery fails
    /// the capture gate.
    #[error("{0}")]
    InvalidServerUrl(#[from] crate::profile::InvalidServerUrl),

    /// The `--profile` or `UPTRAKIT_PROFILE` value is not a valid profile name.
    #[error("{0}")]
    InvalidProfileSelection(#[from] crate::profile::ParseProfileSelectionError),

    #[error("directory error: {0}")]
    Directory(#[from] uptrakit_directories::DirectoryError),

    #[error("{0}")]
    Store(#[from] crate::store::StoreError),

    #[error("YAML serialization error: {0}")]
    Yaml(String),

    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Report<CliError>>;

impl_report_conversion! {
    uptrakit_openapi_client::ReqwestError => CliError::Http,
    std::io::Error                        => CliError::Io,
    serde_json::Error                     => CliError::Json,
    uptrakit_directories::DirectoryError  => CliError::Directory,
    crate::store::StoreError              => CliError::Store,
    crate::profile::InvalidServerUrl      => CliError::InvalidServerUrl,
    crate::profile::ParseProfileSelectionError => CliError::InvalidProfileSelection,
}

impl_report_conversion!(serde_yaml_ng::Error => CliError, |e| CliError::Yaml(e.to_string()));

impl_report_conversion!(uptrakit_openapi_client::ClientError => CliError, |e| {
    match e {
        uptrakit_openapi_client::ClientError::Http(inner) => CliError::Http(inner),
        uptrakit_openapi_client::ClientError::Json(inner) => CliError::Json(inner),
        uptrakit_openapi_client::ClientError::Api { status, message } => CliError::Api { status, message },
        uptrakit_openapi_client::ClientError::RateLimited { retry_after_seconds } => CliError::Api {
            status: uptrakit_openapi_client::StatusCode::TOO_MANY_REQUESTS,
            message: match retry_after_seconds {
                Some(secs) => format!("Rate limited (retry after {secs}s)"),
                None => "Rate limited".to_string(),
            },
        },
        uptrakit_openapi_client::ClientError::NotFound(msg) => CliError::Api { status: uptrakit_openapi_client::StatusCode::NOT_FOUND, message: msg },
        uptrakit_openapi_client::ClientError::NotAuthenticated => CliError::NotLoggedIn,
        uptrakit_openapi_client::ClientError::InvalidMethod(msg) => CliError::Other(format!("Invalid HTTP method: {msg}")),
        uptrakit_openapi_client::ClientError::OAuthError(err) => CliError::Api {
            status: uptrakit_openapi_client::StatusCode::BAD_REQUEST,
            message: format!("OAuth error: {:?}", err.error),
        },
    }
});
