//! Keyed CLI auth-profile store: the on-disk model plus its plain
//! (unlocked) I/O.
//!
//! `config.json` (config dir, non-secret) holds a [`Config`] keyed by
//! [`crate::profile::ProfileName`]; `credentials.json` (state dir, `0600`)
//! holds the matching [`Credentials`]. Every I/O function takes an explicit
//! `&AppDirs` handle rather than resolving one internally, so callers (and
//! tests) control exactly which directories are touched.
//!
//! Locking is out of scope here — it lands in a later task. What *is* in
//! scope: the fail-closed **unlocked read primitive**
//! ([`read_store_unlocked`]), the single layer every load (and, later, every
//! locked re-read) goes through. For each file it gates the parsed JSON's
//! untyped shape before trusting it, then runs every profile-map key (and
//! `config.json`'s `default_profile` value) through [`ProfileName::from_str`],
//! and only then deserializes into the typed [`Config`]/[`Credentials`]
//! structs — see the module-level docs on [`gate_store_shape`] for why the
//! shape gate cannot be skipped. A legacy scalar file (the pre-profile shape)
//! deserializes as an *empty* profile set: unknown top-level fields
//! (`server`, `ca_pem`, `token`) are silently ignored by serde, and
//! `#[serde(default)]` fills the `profiles`/`tokens` maps and
//! `default_profile` with their empty defaults. This is proven by a real
//! deserialization test below, not merely asserted.

use std::collections::BTreeMap;
use std::path::Path;

use rootcause::prelude::*;
use serde::{Deserialize, Serialize};
use uptrakit_directories::AppDirs;
use uptrakit_shared_types::SecretString;

use crate::error::Result;
use crate::profile::ProfileName;

/// Non-secret, per-profile connection settings (`config.json`).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileConfig {
    pub server: String,
    /// `None` marks a pin-only entry (CA trust established before login).
    #[serde(default)]
    pub email: Option<String>,
    /// PEM-encoded certificate of the trusted controller CA.
    /// `None` = use system roots.
    #[serde(default)]
    pub ca_pem: Option<String>,
}

impl ProfileConfig {
    #[must_use]
    pub fn new(server: String, email: Option<String>, ca_pem: Option<String>) -> Self {
        Self {
            server,
            email,
            ca_pem,
        }
    }
}

/// Keyed store of non-secret profile settings (`config.json`).
#[non_exhaustive]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub profiles: BTreeMap<ProfileName, ProfileConfig>,
    #[serde(default)]
    pub default_profile: Option<ProfileName>,
}

/// Secret per-profile credential (`credentials.json`, `0600`).
#[non_exhaustive]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileCredential {
    pub token: SecretString,
}

impl ProfileCredential {
    #[must_use]
    pub fn new(token: SecretString) -> Self {
        Self { token }
    }
}

/// Keyed store of secret per-profile credentials (`credentials.json`).
#[non_exhaustive]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Credentials {
    #[serde(default)]
    pub tokens: BTreeMap<ProfileName, ProfileCredential>,
}

// ---------------------------------------------------------------------
// Fail-closed unlocked read primitive
// ---------------------------------------------------------------------

/// Field name of the profile map inside `config.json`.
const CONFIG_MAP_FIELD: &str = "profiles";

/// Field name of the token map inside `credentials.json`.
const CREDENTIALS_MAP_FIELD: &str = "tokens";

/// Errors raised by the store's untyped shape gate and key pre-pass, before
/// any typed deserialization is attempted. Every variant names the file path
/// and (where applicable) the offending key or field — never a value: a
/// `credentials.json` entry value holds token material, and this error type
/// must never carry it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The file's top-level JSON value is not an object (e.g. an array).
    #[error("store file '{path}' is not a JSON object at the top level")]
    TopLevelNotObject { path: String },

    /// The `profiles`/`tokens` field is present but is not a JSON object.
    #[error("store file '{path}' field '{field}' is not a JSON object")]
    FieldNotObject { path: String, field: String },

    /// `default_profile` is present but is neither a JSON string nor `null`.
    #[error("store file '{path}' field 'default_profile' is not a JSON string or null")]
    DefaultProfileNotStringOrNull { path: String },

    /// A map-entry value is present but is not a JSON object.
    #[error("store file '{path}' entry '{key}' is not a JSON object")]
    EntryValueNotObject { path: String, key: String },

    /// A profile-map key failed [`ProfileName::from_str`].
    #[error("store file '{path}' has an invalid profile key '{key}': {reason}")]
    InvalidKey {
        path: String,
        key: String,
        reason: String,
    },

    /// The `default_profile` string value failed [`ProfileName::from_str`].
    #[error("store file '{path}' has an invalid 'default_profile' value: {reason}")]
    InvalidDefaultProfile { path: String, reason: String },
}

/// Result alias for the shape-gate and key-pre-pass helpers below, whose
/// errors are always [`StoreError`] before [`crate::error::Result`]'s
/// `.context_to()` folds them into [`crate::error::CliError::Store`].
type StoreResult<T> = std::result::Result<T, rootcause::prelude::Report<StoreError>>;

/// Gate a parsed store file's untyped shape before any key parsing or typed
/// deserialization is attempted.
///
/// Load-bearing, not belt-and-braces: serde's derived struct `Deserialize`
/// also accepts the JSON **sequence** form and silently ignores unknown
/// fields, so a top-level array (`[]`, or a populated
/// `[{...}, "name"]`) deserializes *cleanly* into [`Config`]/[`Credentials`]
/// — an empty array would be indistinguishable from the legacy-file "no
/// profiles" outcome, and a one-element array as a profile value would
/// populate [`ProfileConfig`]/[`ProfileCredential`] positionally. Typed
/// deserialization alone cannot produce this error; this gate must run
/// first, on the untyped [`serde_json::Value`].
///
/// Checks, in order: the top-level value is a JSON object; the named
/// `map_field` (when present) is a JSON object; `default_profile` (when
/// `check_default_profile` and present) is a JSON string or `null`; every
/// map-entry value is a JSON object (naming the offending key, never the
/// value — a `credentials.json` entry value holds token material).
fn gate_store_shape(
    value: &serde_json::Value,
    path: &str,
    map_field: &str,
    check_default_profile: bool,
) -> StoreResult<()> {
    let top = value.as_object().ok_or_else(|| {
        report!(StoreError::TopLevelNotObject {
            path: path.to_string(),
        })
    })?;

    if let Some(map_value) = top.get(map_field) {
        let map_obj = map_value.as_object().ok_or_else(|| {
            report!(StoreError::FieldNotObject {
                path: path.to_string(),
                field: map_field.to_string(),
            })
        })?;
        for (key, entry) in map_obj {
            if !entry.is_object() {
                bail!(StoreError::EntryValueNotObject {
                    path: path.to_string(),
                    key: key.clone(),
                });
            }
        }
    }

    if check_default_profile
        && let Some(default_profile) = top.get("default_profile")
        && !default_profile.is_string()
        && !default_profile.is_null()
    {
        bail!(StoreError::DefaultProfileNotStringOrNull {
            path: path.to_string(),
        });
    }

    Ok(())
}

/// Run every key of the `map_field` map through [`ProfileName::from_str`].
/// Must run only after [`gate_store_shape`] has confirmed the field, when
/// present, is an object.
fn validate_map_keys(value: &serde_json::Value, path: &str, map_field: &str) -> StoreResult<()> {
    let Some(map_obj) = value.get(map_field).and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    for key in map_obj.keys() {
        key.parse::<ProfileName>().map_err(|e| {
            report!(StoreError::InvalidKey {
                path: path.to_string(),
                key: key.clone(),
                reason: e.to_string(),
            })
        })?;
    }
    Ok(())
}

/// Run `config.json`'s `default_profile` string value (when present and
/// non-null) through [`ProfileName::from_str`]. Must run only after
/// [`gate_store_shape`] has confirmed the field, when present, is a string
/// or `null`.
fn validate_default_profile_value(value: &serde_json::Value, path: &str) -> StoreResult<()> {
    let Some(default_profile) = value
        .get("default_profile")
        .and_then(serde_json::Value::as_str)
    else {
        return Ok(());
    };
    default_profile.parse::<ProfileName>().map_err(|e| {
        report!(StoreError::InvalidDefaultProfile {
            path: path.to_string(),
            reason: e.to_string(),
        })
    })?;
    Ok(())
}

/// Read and fail-closed-validate `config.json` at `path`, or [`Config::default`]
/// when the file does not exist.
fn read_config_unlocked(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let data = std::fs::read_to_string(path).context_to()?;
    let path_display = path.display().to_string();

    let untyped: serde_json::Value = serde_json::from_str(&data).context_to()?;
    gate_store_shape(&untyped, &path_display, CONFIG_MAP_FIELD, true).context_to()?;
    validate_map_keys(&untyped, &path_display, CONFIG_MAP_FIELD).context_to()?;
    validate_default_profile_value(&untyped, &path_display).context_to()?;
    drop(untyped);

    serde_json::from_str(&data).context_to()
}

/// Read and fail-closed-validate `credentials.json` at `path`, or
/// [`Credentials::default`] when the file does not exist.
///
/// The untyped [`serde_json::Value`] parsed here holds token material in a
/// plain, `Debug`-printing type — the opposite of [`SecretString`]. It is
/// dropped as soon as the shape gate and key pre-pass are done and is never
/// carried into an error, a `rootcause` attachment, or a log; only the typed
/// [`Credentials`] (whose token fields are `SecretString`) survives past
/// this function.
fn read_credentials_unlocked(path: &Path) -> Result<Credentials> {
    if !path.exists() {
        return Ok(Credentials::default());
    }
    let data = std::fs::read_to_string(path).context_to()?;
    let path_display = path.display().to_string();

    let untyped: serde_json::Value = serde_json::from_str(&data).context_to()?;
    gate_store_shape(&untyped, &path_display, CREDENTIALS_MAP_FIELD, false).context_to()?;
    validate_map_keys(&untyped, &path_display, CREDENTIALS_MAP_FIELD).context_to()?;
    drop(untyped);

    serde_json::from_str(&data).context_to()
}

/// Fail-closed unlocked read of both store files: `config.json` and
/// `credentials.json`.
///
/// The single layer every load — and, once locking lands, every locked
/// re-read — goes through. Reads both files even when only one half is
/// needed (see [`load_config`]/[`load_credentials`]) so a load fails closed
/// on either corrupt file. A missing file yields that file's `Default`.
pub fn read_store_unlocked(dirs: &AppDirs) -> Result<(Config, Credentials)> {
    let config_path = dirs.config_path("config.json").context_to()?;
    let credentials_path = dirs.state_path("credentials.json").context_to()?;

    let config = read_config_unlocked(&config_path)?;
    let credentials = read_credentials_unlocked(&credentials_path)?;

    Ok((config, credentials))
}

pub fn load_config(dirs: &AppDirs) -> Result<Config> {
    Ok(read_store_unlocked(dirs)?.0)
}

pub async fn save_config(dirs: &AppDirs, config: &Config) -> Result<()> {
    dirs.ensure_config_dir().await.context_to()?;
    let path = dirs.config_path("config.json").context_to()?;
    let data = serde_json::to_string_pretty(config).context_to()?;
    uptrakit_directories::write_secure_file_str(&path, &data)
        .await
        .context_to()
}

pub fn load_credentials(dirs: &AppDirs) -> Result<Credentials> {
    Ok(read_store_unlocked(dirs)?.1)
}

pub async fn save_credentials(dirs: &AppDirs, creds: &Credentials) -> Result<()> {
    dirs.ensure_state_dir().await.context_to()?;
    let path = dirs.state_path("credentials.json").context_to()?;
    let data = serde_json::to_string_pretty(creds).context_to()?;
    uptrakit_directories::write_secure_file_str(&path, &data)
        .await
        .context_to()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dirs() -> (tempfile::TempDir, tempfile::TempDir, AppDirs) {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let state_dir = tempfile::tempdir().expect("temp state dir");
        let dirs = AppDirs::resolve("cli", Some(config_dir.path()), Some(state_dir.path()))
            .expect("resolve AppDirs");
        (config_dir, state_dir, dirs)
    }

    fn sample_config() -> Config {
        let a: ProfileName = "prod".parse().expect("valid name");
        let b: ProfileName = "staging".parse().expect("valid name");
        let mut profiles = BTreeMap::new();
        profiles.insert(
            a.clone(),
            ProfileConfig::new(
                "https://prod.example.com".into(),
                Some("a@example.com".into()),
                None,
            ),
        );
        profiles.insert(
            b,
            ProfileConfig::new(
                "https://staging.example.com".into(),
                None,
                Some("-----BEGIN CERTIFICATE-----\nABC\n-----END CERTIFICATE-----\n".into()),
            ),
        );
        Config {
            profiles,
            default_profile: Some(a),
        }
    }

    fn sample_credentials() -> Credentials {
        let a: ProfileName = "prod".parse().expect("valid name");
        let mut tokens = BTreeMap::new();
        tokens.insert(a, ProfileCredential::new(SecretString::new("tok-value")));
        Credentials { tokens }
    }

    #[test]
    fn keyed_config_roundtrip_preserves_default_profile_and_entries() {
        let original = sample_config();
        let json = serde_json::to_string(&original).expect("serialize");
        let parsed: Config = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.default_profile, original.default_profile);
        assert_eq!(parsed.profiles.len(), original.profiles.len());
        for (name, cfg) in &original.profiles {
            assert_eq!(parsed.profiles.get(name), Some(cfg));
        }
    }

    #[test]
    fn keyed_credentials_roundtrip() {
        let original = sample_credentials();
        let json = serde_json::to_string(&original).expect("serialize");
        let parsed: Credentials = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.tokens.len(), original.tokens.len());
        for (name, cred) in &original.tokens {
            let parsed_cred = parsed.tokens.get(name).expect("present");
            assert_eq!(
                parsed_cred.token.expose_secret(),
                cred.token.expose_secret()
            );
        }
    }

    /// Real-deserialization proof: a legacy scalar `config.json` (pre-profile
    /// shape) must load as an *empty* profile set, not error and not silently
    /// resurrect a phantom profile.
    #[test]
    fn legacy_scalar_config_deserializes_as_empty_profile_set() {
        let legacy = r#"{"server":"https://example.com","ca_pem":"-----BEGIN CERTIFICATE-----\nX\n-----END CERTIFICATE-----\n"}"#;
        let parsed: Config =
            serde_json::from_str(legacy).expect("deserialize legacy scalar config");
        assert!(parsed.profiles.is_empty());
        assert_eq!(parsed.default_profile, None);
    }

    /// Real-deserialization proof: a legacy scalar `credentials.json` must
    /// load as an empty token map.
    #[test]
    fn legacy_scalar_credentials_deserializes_as_empty_token_set() {
        let legacy = r#"{"token":"some-old-token"}"#;
        let parsed: Credentials =
            serde_json::from_str(legacy).expect("deserialize legacy scalar credentials");
        assert!(parsed.tokens.is_empty());
    }

    #[test]
    fn secret_string_never_appears_in_debug_output() {
        let creds = sample_credentials();
        let debug = format!("{creds:?}");
        assert!(
            !debug.contains("tok-value"),
            "raw token leaked into Debug output: {debug}"
        );

        let cred = ProfileCredential::new(SecretString::new("another-secret"));
        let debug = format!("{cred:?}");
        assert!(
            !debug.contains("another-secret"),
            "raw token leaked into Debug output: {debug}"
        );
    }

    #[tokio::test]
    async fn missing_files_load_as_default() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let config = load_config(&dirs).expect("load missing config");
        assert!(config.profiles.is_empty());
        assert_eq!(config.default_profile, None);

        let creds = load_credentials(&dirs).expect("load missing credentials");
        assert!(creds.tokens.is_empty());
    }

    #[tokio::test]
    async fn save_then_load_config_roundtrips_through_disk() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let original = sample_config();
        save_config(&dirs, &original).await.expect("save config");
        let loaded = load_config(&dirs).expect("load config");
        assert_eq!(loaded.default_profile, original.default_profile);
        assert_eq!(loaded.profiles.len(), original.profiles.len());
    }

    #[tokio::test]
    async fn save_then_load_credentials_roundtrips_through_disk() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let original = sample_credentials();
        save_credentials(&dirs, &original)
            .await
            .expect("save credentials");
        let loaded = load_credentials(&dirs).expect("load credentials");
        assert_eq!(loaded.tokens.len(), original.tokens.len());
    }

    /// Seam isolation: two distinct temp `AppDirs` handles must never observe
    /// each other's on-disk state.
    #[tokio::test]
    async fn two_temp_handles_are_fully_isolated() {
        let (_cfg_dir_a, _state_dir_a, dirs_a) = test_dirs();
        let (_cfg_dir_b, _state_dir_b, dirs_b) = test_dirs();

        let mut config_a = Config::default();
        let name_a: ProfileName = "handle-a".parse().expect("valid name");
        config_a.profiles.insert(
            name_a.clone(),
            ProfileConfig::new("https://a.example.com".into(), None, None),
        );
        config_a.default_profile = Some(name_a);
        save_config(&dirs_a, &config_a).await.expect("save a");

        // dirs_b never had anything written to it — must still load empty.
        let loaded_b = load_config(&dirs_b).expect("load b");
        assert!(
            loaded_b.profiles.is_empty(),
            "handle b observed handle a's on-disk state"
        );

        let loaded_a = load_config(&dirs_a).expect("load a");
        assert_eq!(loaded_a.profiles.len(), 1);
    }

    // -- fail-closed unlocked read primitive --------------------------------

    fn write_raw_config(dirs: &AppDirs, raw: &str) {
        let path = dirs.config_path("config.json").expect("config path");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, raw).expect("write raw config");
    }

    fn write_raw_credentials(dirs: &AppDirs, raw: &str) {
        let path = dirs.state_path("credentials.json").expect("state path");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, raw).expect("write raw credentials");
    }

    #[test]
    fn invalid_profile_name_key_in_config_names_path_and_key() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let bad_key = format!("alice{}bob", '\u{200B}');
        write_raw_config(
            &dirs,
            &format!(r#"{{"profiles":{{"{bad_key}":{{"server":"https://x"}}}}}}"#),
        );

        let err = load_config(&dirs).expect_err("must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("config.json"), "got: {msg}");
        assert!(msg.contains(&bad_key), "got: {msg}");
    }

    #[test]
    fn invalid_profile_name_key_in_credentials_names_path_and_key_no_token_leak() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let bad_key = format!("alice{}bob", '\u{200B}');
        write_raw_credentials(
            &dirs,
            &format!(r#"{{"tokens":{{"{bad_key}":{{"token":"super-secret-token"}}}}}}"#),
        );

        let err = load_credentials(&dirs).expect_err("must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("credentials.json"), "got: {msg}");
        assert!(msg.contains(&bad_key), "got: {msg}");
        assert!(
            !msg.contains("super-secret-token"),
            "token material leaked into error: {msg}"
        );
    }

    #[test]
    fn malformed_default_profile_name_names_path_and_reason() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let bad_name = format!("alice{}bob", '\u{200B}');
        write_raw_config(&dirs, &format!(r#"{{"default_profile":"{bad_name}"}}"#));

        let err = load_config(&dirs).expect_err("must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("config.json"), "got: {msg}");
        assert!(msg.contains("default_profile"), "got: {msg}");
    }

    #[test]
    fn top_level_array_in_config_is_rejected_not_empty_store() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_config(&dirs, "[]");

        let err = load_config(&dirs).expect_err("a top-level array must not load as empty store");
        assert!(err.to_string().contains("config.json"));
    }

    #[test]
    fn top_level_array_in_credentials_is_rejected_not_empty_store() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_credentials(&dirs, "[]");

        let err =
            load_credentials(&dirs).expect_err("a top-level array must not load as empty store");
        assert!(err.to_string().contains("credentials.json"));
    }

    #[test]
    fn populated_top_level_array_in_config_is_rejected() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_config(&dirs, r#"[{"server":"https://x"}, "name"]"#);

        let err = load_config(&dirs).expect_err("must fail closed");
        assert!(err.to_string().contains("config.json"));
    }

    #[test]
    fn non_object_profile_value_names_path_shape_reason_and_key() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_config(&dirs, r#"{"profiles":{"k":["https://x"]}}"#);

        let err = load_config(&dirs).expect_err("must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("config.json"), "got: {msg}");
        assert!(msg.contains('k'), "got: {msg}");
    }

    #[test]
    fn plain_string_profile_value_is_rejected() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_config(&dirs, r#"{"profiles":{"k":"https://x"}}"#);

        let err = load_config(&dirs).expect_err("must fail closed");
        assert!(err.to_string().contains("config.json"));
    }

    #[test]
    fn non_object_token_value_names_path_shape_reason_key_no_token_leak() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_credentials(&dirs, r#"{"tokens":{"k":["opaquetoken"]}}"#);

        let err = load_credentials(&dirs).expect_err("must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("credentials.json"), "got: {msg}");
        assert!(msg.contains('k'), "got: {msg}");
        assert!(
            !msg.contains("opaquetoken"),
            "token material leaked into error: {msg}"
        );
    }

    #[test]
    fn wrong_typed_default_profile_fails_at_shape_gate() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        for raw_value in ["[]", "{}", "42"] {
            write_raw_config(&dirs, &format!(r#"{{"default_profile":{raw_value}}}"#));
            let err = load_config(&dirs)
                .expect_err("wrong-typed default_profile must fail at the shape gate");
            assert!(err.to_string().contains("config.json"), "got: {err}");
        }
    }

    #[test]
    fn legacy_scalar_files_still_load_empty_through_primitive() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        write_raw_config(
            &dirs,
            r#"{"server":"https://example.com","ca_pem":"-----BEGIN CERTIFICATE-----\nX\n-----END CERTIFICATE-----\n"}"#,
        );
        write_raw_credentials(&dirs, r#"{"token":"some-old-token"}"#);

        let (config, credentials) = read_store_unlocked(&dirs).expect("loads through primitive");
        assert!(config.profiles.is_empty());
        assert_eq!(config.default_profile, None);
        assert!(credentials.tokens.is_empty());
    }

    #[tokio::test]
    async fn valid_files_roundtrip_through_read_store_unlocked() {
        let (_cfg_dir, _state_dir, dirs) = test_dirs();
        let original_config = sample_config();
        let original_credentials = sample_credentials();
        save_config(&dirs, &original_config)
            .await
            .expect("save config");
        save_credentials(&dirs, &original_credentials)
            .await
            .expect("save credentials");

        let (config, credentials) = read_store_unlocked(&dirs).expect("read via primitive");
        assert_eq!(config.default_profile, original_config.default_profile);
        assert_eq!(config.profiles.len(), original_config.profiles.len());
        assert_eq!(credentials.tokens.len(), original_credentials.tokens.len());
        for (name, cred) in &original_credentials.tokens {
            let loaded_cred = credentials.tokens.get(name).expect("present");
            assert_eq!(
                loaded_cred.token.expose_secret(),
                cred.token.expose_secret()
            );
        }
    }
}
