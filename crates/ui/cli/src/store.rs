//! Keyed CLI auth-profile store: the on-disk model plus its plain
//! (unlocked) I/O.
//!
//! `config.json` (config dir, non-secret) holds a [`Config`] keyed by
//! [`crate::profile::ProfileName`]; `credentials.json` (state dir, `0600`)
//! holds the matching [`Credentials`]. Every I/O function takes an explicit
//! `&AppDirs` handle rather than resolving one internally, so callers (and
//! tests) control exactly which directories are touched.
//!
//! Locking, fail-closed shape gates, and other store-integrity rules from
//! the design spec are out of scope here — they land in a later task. A
//! legacy scalar file (the pre-profile shape) deserializes as an *empty*
//! profile set: unknown top-level fields (`server`, `ca_pem`, `token`) are
//! silently ignored by serde, and `#[serde(default)]` fills the `profiles`/
//! `tokens` maps and `default_profile` with their empty defaults. This is
//! proven by a real deserialization test below, not merely asserted.

use std::collections::BTreeMap;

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

pub fn load_config(dirs: &AppDirs) -> Result<Config> {
    let path = dirs.config_path("config.json").context_to()?;
    if !path.exists() {
        return Ok(Config::default());
    }
    let data = std::fs::read_to_string(&path).context_to()?;
    serde_json::from_str(&data).context_to()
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
    let path = dirs.state_path("credentials.json").context_to()?;
    if !path.exists() {
        return Ok(Credentials::default());
    }
    let data = std::fs::read_to_string(&path).context_to()?;
    serde_json::from_str(&data).context_to()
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
}
