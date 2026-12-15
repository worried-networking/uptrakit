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

    #[error(
        "--server cannot be combined with a profile selection ({server_source} conflicts with \
         {profile_source}); drop --server, or omit --profile to use its stored server"
    )]
    ProfileServerConflict {
        server_source: String,
        profile_source: String,
    },

    #[error("{0}")]
    InvalidServerUrl(#[from] crate::profile::InvalidServerUrl),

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
