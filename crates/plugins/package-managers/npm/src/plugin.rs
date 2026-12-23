#![expect(
    clippy::string_slice,
    reason = "string slices use byte positions derived from ASCII-only content or fixed-length pattern matching; UTF-8 boundary safety is guaranteed by construction"
)]
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use rootcause::prelude::*;
use uptrakit_plugin_infrastructure_core::command::CommandExecutor;
use uptrakit_plugin_infrastructure_core::{
    ConfigModel, ConfigTestKind, HostRequirements, HostRuntime, PluginConfig,
    PluginConfigValidationError, PluginError, PluginFamily, Result, SudoCommandEntry,
    UpstreamRelease, Version, declare_plugin,
};
use uptrakit_plugin_infrastructure_core::{
    PluginHttpClientConfig, SsrfMode, build_plugin_http_client,
};

use crate::config::NpmConfig;

/// Maximum number of retry attempts for transient npm registry request failures.
pub(crate) const FETCH_MAX_RETRIES: usize = 3;

/// Initial backoff delay for npm registry retries.
pub(crate) const FETCH_BACKOFF_BASE: Duration = Duration::from_secs(1);

/// Maximum backoff delay between retry attempts.
pub(crate) const FETCH_BACKOFF_MAX: Duration = Duration::from_secs(10);

/// npm packages that are package-manager infrastructure, not tracked applications.
///
/// These are filtered out during autodiscovery so that tooling does not appear
/// as managed software items alongside real applications.
pub const SYSTEM_NPM_PACKAGES: &[&str] = &["npm", "n", "nvm", "yarn", "pnpm", "corepack"];

/// Pre-release dist-tags that may be emitted when `include_prereleases` is true.
pub(crate) const PRERELEASE_DIST_TAGS: &[&str] = &["next", "beta", "alpha", "rc", "canary"];

/// Validate an npm package identifier.
///
/// Accepts both plain packages and scoped packages (`@scope/name`):
///
/// **Plain packages:**
/// - Between 1 and 214 characters.
/// - Must start with `[a-z0-9]` (no leading `.` or `_`).
/// - May only contain `[a-z0-9\-._]` — no uppercase, no spaces.
/// - Must not contain `..` (path-traversal protection).
///
/// **Scoped packages** (`@scope/name`):
/// - Must start with `@`.
/// - The scope part (before `/`) and the name part (after `/`) each follow
///   the plain package rules above.
pub fn validate_identifier(value: &str) -> std::result::Result<(), PluginConfigValidationError> {
    if value.is_empty() {
        return Err(PluginConfigValidationError::InvalidIdentifier(
            "package_identifier must not be empty".to_string(),
        ));
    }

    if let Some(without_at) = value.strip_prefix('@') {
        // Scoped package: @scope/name
        let slash = without_at.find('/').ok_or_else(|| {
            PluginConfigValidationError::InvalidIdentifier(
                "scoped package_identifier must contain a '/' after the scope".to_string(),
            )
        })?;
        let scope = &without_at[..slash];
        let name = &without_at[slash + 1..];
        validate_npm_name_part(scope, "scope")?;
        validate_npm_name_part(name, "name")?;
        // Total length including `@` and `/`.
        if value.len() > 214 {
            return Err(PluginConfigValidationError::InvalidIdentifier(
                "package_identifier must not exceed 214 characters".to_string(),
            ));
        }
    } else {
        validate_npm_name_part(value, "package")?;
    }

    Ok(())
}

/// Validate a single npm name component (scope or package name).
fn validate_npm_name_part(
    part: &str,
    role: &str,
) -> std::result::Result<(), PluginConfigValidationError> {
    if part.len() > 214 {
        return Err(PluginConfigValidationError::InvalidIdentifier(format!(
            "package_identifier {role} must not exceed 214 characters"
        )));
    }

    let Some(first) = part.chars().next() else {
        return Err(PluginConfigValidationError::InvalidIdentifier(format!(
            "package_identifier {role} must not be empty"
        )));
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(PluginConfigValidationError::InvalidIdentifier(format!(
            "package_identifier {role} must start with a lowercase letter or digit, found '{first}'"
        )));
    }

    for ch in part.chars() {
        if !ch.is_ascii_lowercase() && !ch.is_ascii_digit() && !matches!(ch, '-' | '.' | '_') {
            return Err(PluginConfigValidationError::InvalidIdentifier(format!(
                "package_identifier {role} contains invalid character: '{ch}'"
            )));
        }
    }

    if part.contains("..") {
        return Err(PluginConfigValidationError::InvalidIdentifier(format!(
            "package_identifier {role} must not contain '..'"
        )));
    }

    Ok(())
}

/// Validate an npm version string before it is interpolated into install commands.
///
/// Allows only semver-compatible characters (`[a-zA-Z0-9._+-]`). Rejects:
/// - Empty strings
/// - Protocol prefixes (`file:`, `git+`, `http:`, `https:`) that could redirect npm
///   to attacker-controlled sources
/// - Strings exceeding 256 characters
pub fn validate_version(version: &str) -> std::result::Result<(), PluginConfigValidationError> {
    if version.is_empty() {
        return Err(PluginConfigValidationError::Contract(
            "version must not be empty".to_string(),
        ));
    }
    if version.len() > 256 {
        return Err(PluginConfigValidationError::Contract(
            "version must not exceed 256 characters".to_string(),
        ));
    }
    // Reject protocol prefixes that npm would interpret as non-registry sources.
    for prefix in &["file:", "git+", "http:", "https:"] {
        if version.starts_with(prefix) {
            return Err(PluginConfigValidationError::Contract(format!(
                "version must not start with protocol prefix '{prefix}'"
            )));
        }
    }
    for ch in version.chars() {
        if !ch.is_ascii_alphanumeric() && !matches!(ch, '.' | '_' | '+' | '-') {
            return Err(PluginConfigValidationError::Contract(format!(
                "version contains invalid character: '{ch}'"
            )));
        }
    }
    Ok(())
}

/// The default npm registry base URL.
const DEFAULT_REGISTRY_BASE: &str = "https://registry.npmjs.org";

/// Build the npm dist-tags URL for a package identifier.
///
/// Returns `<base>/-/package/<name>/dist-tags`, the endpoint that
/// `npm dist-tag ls` reads. The response maps each dist-tag to one version,
/// so its size does not grow with the version count of the package.
///
/// Scoped packages (`@scope/name`) are URL-encoded: the `/` is encoded as `%2F`.
///
/// The `registry_base` parameter overrides the default (`https://registry.npmjs.org`).
/// Pass `None` to use the default.
#[must_use]
pub(crate) fn npm_dist_tags_url(package_identifier: &str, registry_base: Option<&str>) -> String {
    let base = registry_base
        .unwrap_or(DEFAULT_REGISTRY_BASE)
        .trim_end_matches('/');
    if let Some(without_at) = package_identifier.strip_prefix('@') {
        // Encode `@scope/name` as `@scope%2Fname`.
        let encoded = without_at.replacen('/', "%2F", 1);
        format!("{base}/-/package/@{encoded}/dist-tags")
    } else {
        format!("{base}/-/package/{package_identifier}/dist-tags")
    }
}

/// Build the npm website URL for a specific package version.
pub fn npm_release_url(package_identifier: &str, version: &str) -> String {
    format!("https://www.npmjs.com/package/{package_identifier}/v/{version}")
}

/// Plugin for the npm package manager.
///
/// Supports:
/// - Installed version detection via `npm list -g <package> --depth=0 --json`.
/// - Controller-side release fetching from the npm registry.
/// - Autodiscovery of globally-installed npm packages.
/// - Privileged updates via `npm install -g <package>@<version>`.
pub struct NpmPlugin {
    pub(crate) config: NpmConfig,
    pub(crate) executor: Arc<dyn CommandExecutor>,
    pub(crate) client: reqwest::Client,
}

impl NpmPlugin {
    /// Create a new npm plugin with the given configuration and host runtime.
    pub fn new(
        config: NpmConfig,
        runtime: Arc<dyn HostRuntime>,
    ) -> std::result::Result<Self, String> {
        let executor = runtime.executor();
        config.validate().map_err(|e| e.to_string())?;

        // Use a permissive SSRF resolver for custom (potentially private/LAN)
        // registries and a strict resolver for the default npm registry.
        let ssrf_mode = if config.registry_url.is_some() {
            SsrfMode::Permissive
        } else {
            SsrfMode::Strict
        };

        let client = build_plugin_http_client(PluginHttpClientConfig {
            user_agent: concat!(
                "uptrakit-plugin-package-manager-npm/",
                env!("CARGO_PKG_VERSION")
            ),
            ssrf_mode,
            ..Default::default()
        })
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;

        Ok(Self {
            config,
            executor,
            client,
        })
    }

    /// Sudo commands required by this plugin.
    fn required_sudo_commands(_config: &serde_json::Value) -> Vec<SudoCommandEntry> {
        // `install -g *` covers both `npm install -g PKG@VER` and
        // batch `npm install -g PKG1@VER1 PKG2@VER2 ...`.
        vec![
            SudoCommandEntry::new("npm", "Install or upgrade a global npm package")
                .with_args_suffix(Cow::Borrowed("install -g *")),
        ]
    }

    pub(crate) fn require_package_identifier(&self, package_identifier: &str) -> Result<()> {
        uptrakit_plugin_infrastructure_core::require_package_identifier(
            package_identifier,
            validate_identifier,
        )
    }

    /// Parse installed version from `npm list -g <package> --depth=0 --json` output.
    ///
    /// Expected JSON shape:
    /// ```json
    /// { "dependencies": { "<package>": { "version": "X.Y.Z" } } }
    /// ```
    pub(crate) fn parse_npm_list_version(output: &str, package: &str) -> Option<String> {
        let json: serde_json::Value = serde_json::from_str(output).ok()?;
        let version = json
            .get("dependencies")?
            .get(package)?
            .get("version")?
            .as_str()?
            .to_string();
        if version.is_empty() {
            None
        } else {
            Some(version)
        }
    }

    /// Check that the output of a zero-exit `npm list --json` is JSON.
    ///
    /// A parse failure signals a tool malfunction (truncated output, non-json
    /// noise), not an empty install, so it must surface as an error (discovery
    /// contract: failures set error, empty means empty).
    pub(crate) fn require_npm_list_json(output: &str) -> Result<()> {
        if serde_json::from_str::<serde_json::Value>(output).is_err() {
            bail!(PluginError::PluginInternal(
                "npm list -g returned unparseable json output".to_string()
            ));
        }
        Ok(())
    }

    /// Parse all globally installed packages from `npm list -g --depth=0 --json`.
    ///
    /// Returns `(name, version)` pairs for all entries in `dependencies`.
    pub(crate) fn parse_npm_list_all(output: &str) -> Vec<(String, String)> {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(output) else {
            return vec![];
        };
        let Some(deps) = json.get("dependencies").and_then(|d| d.as_object()) else {
            return vec![];
        };
        deps.iter()
            .filter_map(|(name, info)| {
                let version = info.get("version")?.as_str()?.to_string();
                if version.is_empty() {
                    None
                } else {
                    Some((name.clone(), version))
                }
            })
            .collect()
    }

    /// Parse upstream releases from an npm dist-tags response.
    ///
    /// The response of `GET <registry>/-/package/<name>/dist-tags` is a flat
    /// object that maps each dist-tag to a version, for example
    /// `{"latest":"2.50.9","next":"2.50.5"}`. Reads `latest` as the primary
    /// release. If `include_prereleases` is enabled, also emits entries for the
    /// dist-tags `next`, `beta`, `alpha`, `rc`, `canary`, deduplicated against
    /// the `latest` version.
    ///
    /// The endpoint carries no publish time, so `published_at` stays `None`.
    #[must_use]
    pub(crate) fn parse_dist_tags(
        &self,
        json: &serde_json::Value,
        package_identifier: &str,
    ) -> Vec<UpstreamRelease> {
        let Some(dist_tags) = json.as_object() else {
            return vec![];
        };

        let mut releases = Vec::new();
        let mut seen_versions = HashSet::new();

        // Always emit `latest`.
        if let Some(latest_version) = dist_tags.get("latest").and_then(|v| v.as_str()) {
            seen_versions.insert(latest_version.to_string());
            releases.push(UpstreamRelease::new(
                Version::new(latest_version),
                latest_version.to_string(),
                false,
                npm_release_url(package_identifier, latest_version),
            ));
        }

        // Emit pre-release dist-tags if configured.
        if self.config.include_prereleases {
            for tag in PRERELEASE_DIST_TAGS {
                let Some(version) = dist_tags.get(*tag).and_then(|v| v.as_str()) else {
                    continue;
                };
                if !seen_versions.insert(version.to_string()) {
                    // Already emitted (matches `latest`).
                    continue;
                }
                releases.push(UpstreamRelease::new(
                    Version::new(version),
                    version.to_string(),
                    true,
                    npm_release_url(package_identifier, version),
                ));
            }
        }

        releases
    }
}

declare_plugin!(NpmPlugin, NpmConfig, "package-manager.npm", {
    display_name: "npm",
    family: PluginFamily::Software,
    config_model: ConfigModel::PluginConfig,
    host_requirements: HostRequirements::POSIX,
    config_test: [ConfigTestKind::Connectivity, ConfigTestKind::VersionDetection],
    roles: [
        Discoverer,
        VersionDetector,
        ReleaseFetcher { host_requirements: HostRequirements::CONTROLLER_ONLY },
        UpdateExecutor,
    ],
    sudo: NpmPlugin::required_sudo_commands,
});

#[cfg(test)]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "test assertions use assert!(result.is_ok()) pattern"
    )]
    use super::*;
    use uptrakit_plugin_infrastructure_core::testing::{
        FixedOutputExecutor, test_runtime, test_runtime_with_executor,
    };
    use uptrakit_plugin_infrastructure_core::{PluginCapability, PluginMeta};

    // ── validate_identifier ───────────────────────────────────────────────────

    #[test]
    fn validate_identifier_plain_simple() {
        assert!(validate_identifier("n8n").is_ok());
        assert!(validate_identifier("typescript").is_ok());
        assert!(validate_identifier("pm2").is_ok());
    }

    #[test]
    fn validate_identifier_plain_with_allowed_chars() {
        assert!(validate_identifier("my-package").is_ok());
        assert!(validate_identifier("my.package").is_ok());
        assert!(validate_identifier("my_package").is_ok());
    }

    #[test]
    fn validate_identifier_plain_starts_with_digit() {
        assert!(validate_identifier("2check").is_ok());
    }

    #[test]
    fn validate_identifier_scoped_valid() {
        assert!(validate_identifier("@angular/cli").is_ok());
        assert!(validate_identifier("@nestjs/cli").is_ok());
        assert!(validate_identifier("@scope/name").is_ok());
    }

    #[test]
    fn validate_identifier_empty_fails() {
        let err = validate_identifier("").expect_err("should fail");
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn validate_identifier_uppercase_fails() {
        assert!(validate_identifier("MyPackage").is_err());
    }

    #[test]
    fn validate_identifier_space_fails() {
        assert!(validate_identifier("my package").is_err());
    }

    #[test]
    fn validate_identifier_path_traversal_fails() {
        assert!(validate_identifier("foo..bar").is_err());
    }

    #[test]
    fn validate_identifier_leading_dot_fails() {
        assert!(validate_identifier(".foo").is_err());
    }

    #[test]
    fn validate_identifier_leading_underscore_fails() {
        // npm doesn't allow leading `_` in package names
        assert!(validate_identifier("_foo").is_err());
    }

    #[test]
    fn validate_identifier_scoped_missing_slash_fails() {
        assert!(validate_identifier("@scope-only").is_err());
    }

    #[test]
    fn validate_identifier_scoped_empty_name_fails() {
        assert!(validate_identifier("@scope/").is_err());
    }

    #[test]
    fn validate_identifier_scoped_empty_scope_fails() {
        assert!(validate_identifier("@/name").is_err());
    }

    #[test]
    fn validate_identifier_scoped_path_traversal_fails() {
        assert!(validate_identifier("@scope/foo..bar").is_err());
    }

    #[test]
    fn validate_identifier_too_long_fails() {
        let long = "a".repeat(215);
        assert!(validate_identifier(&long).is_err());
    }

    // ── npm_dist_tags_url ─────────────────────────────────────────────────────

    #[test]
    fn dist_tags_url_plain_package() {
        assert_eq!(
            npm_dist_tags_url("n8n", None),
            "https://registry.npmjs.org/-/package/n8n/dist-tags"
        );
    }

    #[test]
    fn dist_tags_url_scoped_package() {
        assert_eq!(
            npm_dist_tags_url("@angular/cli", None),
            "https://registry.npmjs.org/-/package/@angular%2Fcli/dist-tags"
        );
    }

    #[test]
    fn dist_tags_url_scoped_nested_slash_only_encodes_first() {
        // Only the first `/` after the scope is encoded.
        assert_eq!(
            npm_dist_tags_url("@scope/name/sub", None),
            "https://registry.npmjs.org/-/package/@scope%2Fname/sub/dist-tags"
        );
    }

    #[test]
    fn dist_tags_url_custom_base() {
        assert_eq!(
            npm_dist_tags_url("lodash", Some("https://my.registry.example.com")),
            "https://my.registry.example.com/-/package/lodash/dist-tags"
        );
        assert_eq!(
            npm_dist_tags_url("@scope/pkg", Some("https://my.registry.example.com/")),
            "https://my.registry.example.com/-/package/@scope%2Fpkg/dist-tags"
        );
    }

    #[test]
    fn dist_tags_url_custom_base_keeps_path_prefix() {
        // Repository managers serve npm under a path prefix.
        assert_eq!(
            npm_dist_tags_url(
                "lodash",
                Some("https://nexus.example.com/repository/npm-proxy/")
            ),
            "https://nexus.example.com/repository/npm-proxy/-/package/lodash/dist-tags"
        );
    }

    // ── npm_release_url ───────────────────────────────────────────────────────

    #[test]
    fn release_url_plain() {
        assert_eq!(
            npm_release_url("n8n", "1.2.3"),
            "https://www.npmjs.com/package/n8n/v/1.2.3"
        );
    }

    #[test]
    fn release_url_scoped() {
        assert_eq!(
            npm_release_url("@angular/cli", "17.0.0"),
            "https://www.npmjs.com/package/@angular/cli/v/17.0.0"
        );
    }

    // ── parse_npm_list_version ────────────────────────────────────────────────

    #[test]
    fn parse_npm_list_version_found() {
        let json = r#"{"dependencies":{"n8n":{"version":"1.18.0"}}}"#;
        assert_eq!(
            NpmPlugin::parse_npm_list_version(json, "n8n"),
            Some("1.18.0".to_string())
        );
    }

    #[test]
    fn parse_npm_list_version_not_found() {
        let json = r#"{"dependencies":{}}"#;
        assert_eq!(NpmPlugin::parse_npm_list_version(json, "n8n"), None);
    }

    #[test]
    fn parse_npm_list_version_no_dependencies_key() {
        let json = r#"{}"#;
        assert_eq!(NpmPlugin::parse_npm_list_version(json, "n8n"), None);
    }

    #[test]
    fn parse_npm_list_version_malformed_json() {
        assert_eq!(NpmPlugin::parse_npm_list_version("not json", "n8n"), None);
    }

    // ── parse_npm_list_all ────────────────────────────────────────────────────

    #[test]
    fn parse_npm_list_all_multiple() {
        let json = r#"{"dependencies":{"n8n":{"version":"1.18.0"},"pm2":{"version":"5.3.0"}}}"#;
        let result = NpmPlugin::parse_npm_list_all(json);
        assert_eq!(result.len(), 2);
        let n8n = result.iter().find(|(n, _)| n == "n8n").expect("n8n");
        assert_eq!(n8n.1, "1.18.0");
        let pm2 = result.iter().find(|(n, _)| n == "pm2").expect("pm2");
        assert_eq!(pm2.1, "5.3.0");
    }

    #[test]
    fn parse_npm_list_all_empty_deps() {
        let json = r#"{"dependencies":{}}"#;
        assert!(NpmPlugin::parse_npm_list_all(json).is_empty());
    }

    #[test]
    fn parse_npm_list_all_no_deps_key() {
        let json = r#"{}"#;
        assert!(NpmPlugin::parse_npm_list_all(json).is_empty());
    }

    // ── parse_dist_tags ───────────────────────────────────────────────────────

    #[test]
    fn parse_dist_tags_latest_only() {
        let plugin = NpmPlugin::new(NpmConfig::default(), test_runtime()).expect("create");
        let json = serde_json::json!({ "latest": "1.18.0", "next": "1.19.0-beta.1" });
        let releases = plugin.parse_dist_tags(&json, "n8n");
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].tag, "1.18.0");
        assert!(!releases[0].is_prerelease);
        assert!(releases[0].published_at.is_none());
    }

    #[test]
    fn parse_dist_tags_with_prereleases() {
        let config = NpmConfig {
            include_prereleases: true,
            registry_url: None,
        };
        let plugin = NpmPlugin::new(config, test_runtime()).expect("create");
        let json = serde_json::json!({
            "latest": "1.18.0",
            "next": "1.19.0-beta.1",
            "beta": "1.19.0-beta.1"
        });
        let releases = plugin.parse_dist_tags(&json, "n8n");
        // latest + next (beta deduped against next's version)
        assert_eq!(releases.len(), 2);
        assert!(
            releases
                .iter()
                .any(|r| r.tag == "1.18.0" && !r.is_prerelease)
        );
        assert!(
            releases
                .iter()
                .any(|r| r.tag == "1.19.0-beta.1" && r.is_prerelease)
        );
        for (tag, url) in [
            ("1.18.0", "https://www.npmjs.com/package/n8n/v/1.18.0"),
            (
                "1.19.0-beta.1",
                "https://www.npmjs.com/package/n8n/v/1.19.0-beta.1",
            ),
        ] {
            let release = releases
                .iter()
                .find(|r| r.tag == tag)
                .expect("release present");
            assert_eq!(release.version.to_string(), tag);
            assert_eq!(release.release_url, url);
        }
    }

    #[test]
    fn parse_dist_tags_reads_next_tag() {
        let config = NpmConfig {
            include_prereleases: true,
            registry_url: None,
        };
        let plugin = NpmPlugin::new(config, test_runtime()).expect("create");
        let json = serde_json::json!({ "latest": "1.18.0", "next": "1.19.0-next.1" });
        let releases = plugin.parse_dist_tags(&json, "n8n");
        assert_eq!(releases.len(), 2);
        assert!(
            releases
                .iter()
                .any(|r| r.tag == "1.19.0-next.1" && r.is_prerelease)
        );
    }

    #[test]
    fn parse_dist_tags_reads_alpha_rc_and_canary_tags() {
        let config = NpmConfig {
            include_prereleases: true,
            registry_url: None,
        };
        let plugin = NpmPlugin::new(config, test_runtime()).expect("create");
        // `foo` is not a pre-release dist-tag, so it must not be emitted.
        let json = serde_json::json!({
            "latest": "1.0.0",
            "alpha": "1.1.0-alpha.1",
            "rc": "1.1.0-rc.1",
            "canary": "1.1.0-canary.1",
            "foo": "9.9.9"
        });
        let mut tags: Vec<(String, bool)> = plugin
            .parse_dist_tags(&json, "n8n")
            .into_iter()
            .map(|r| (r.tag, r.is_prerelease))
            .collect();
        tags.sort();
        assert_eq!(
            tags,
            vec![
                ("1.0.0".to_owned(), false),
                ("1.1.0-alpha.1".to_owned(), true),
                ("1.1.0-canary.1".to_owned(), true),
                ("1.1.0-rc.1".to_owned(), true),
            ]
        );
    }

    #[test]
    fn parse_dist_tags_latest_with_prerelease_suffix() {
        let plugin = NpmPlugin::new(NpmConfig::default(), test_runtime()).expect("create");
        let json = serde_json::json!({ "latest": "2.0.0-next.1" });
        let releases = plugin.parse_dist_tags(&json, "n8n");
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].tag, "2.0.0-next.1");
        assert_eq!(releases[0].version.to_string(), "2.0.0-next.1");
        assert!(!releases[0].is_prerelease);
        assert_eq!(
            releases[0].release_url,
            "https://www.npmjs.com/package/n8n/v/2.0.0-next.1"
        );
    }

    #[test]
    fn parse_dist_tags_prerelease_same_as_latest_deduped() {
        let config = NpmConfig {
            include_prereleases: true,
            registry_url: None,
        };
        let plugin = NpmPlugin::new(config, test_runtime()).expect("create");
        let json = serde_json::json!({ "latest": "1.18.0", "next": "1.18.0" });
        let releases = plugin.parse_dist_tags(&json, "n8n");
        // next version equals latest → deduplicated
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].tag, "1.18.0");
    }

    #[test]
    fn parse_dist_tags_without_latest_is_empty() {
        let plugin = NpmPlugin::new(NpmConfig::default(), test_runtime()).expect("create");
        let json = serde_json::json!({});
        assert!(plugin.parse_dist_tags(&json, "n8n").is_empty());
        // A non-object body (array) carries no dist-tags.
        let array = serde_json::json!(["1.18.0"]);
        assert!(plugin.parse_dist_tags(&array, "n8n").is_empty());
    }

    #[test]
    fn parse_dist_tags_ignores_packument_shape() {
        // The dist-tags endpoint returns a flat object. A nested `dist-tags`
        // key is the packument shape and must not be read.
        let plugin = NpmPlugin::new(NpmConfig::default(), test_runtime()).expect("create");
        let json = serde_json::json!({ "dist-tags": { "latest": "1.18.0" } });
        assert!(plugin.parse_dist_tags(&json, "n8n").is_empty());
    }

    // ── plugin_type_id ──────────────────────────────────────────────────────

    #[test]
    fn npm_plugin_type_id() {
        let plugin = NpmPlugin::new(NpmConfig::default(), test_runtime()).expect("create");
        assert_eq!(plugin.plugin_type_id().as_str(), "package-manager.npm");
    }

    // ── validate_version ────────────────────────────────────────────────────

    #[test]
    fn validate_version_semver() {
        assert!(validate_version("1.18.0").is_ok());
        assert!(validate_version("0.0.1-beta.1").is_ok());
        assert!(validate_version("2.0.0-rc.1+build.123").is_ok());
    }

    #[test]
    fn validate_version_empty_fails() {
        let err = validate_version("").expect_err("should fail");
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn validate_version_too_long_fails() {
        let long = "1".repeat(257);
        assert!(validate_version(&long).is_err());
    }

    #[test]
    fn validate_version_file_protocol_fails() {
        assert!(validate_version("file:../malicious").is_err());
    }

    #[test]
    fn validate_version_git_protocol_fails() {
        assert!(validate_version("git+https://attacker.com").is_err());
    }

    #[test]
    fn validate_version_http_protocol_fails() {
        assert!(validate_version("http://evil.com").is_err());
        assert!(validate_version("https://evil.com").is_err());
    }

    #[test]
    fn validate_version_space_fails() {
        assert!(validate_version("1.0 --flag").is_err());
    }

    #[test]
    fn validate_version_at_sign_fails() {
        assert!(validate_version("1.0@latest").is_err());
    }

    #[test]
    fn validate_version_max_length_ok() {
        let v = "1".repeat(256);
        assert!(validate_version(&v).is_ok());
    }

    // ── descriptor capabilities ────────────────────────────────────────────────

    #[test]
    fn descriptor_capabilities() {
        assert!(
            DESCRIPTOR
                .capabilities
                .contains(&PluginCapability::DiscoverLocalSoftware)
        );
        assert!(
            DESCRIPTOR
                .capabilities
                .contains(&PluginCapability::DetectHostCompatibility)
        );
        assert!(
            DESCRIPTOR
                .capabilities
                .contains(&PluginCapability::VersionDetection)
        );
        assert!(
            DESCRIPTOR
                .capabilities
                .contains(&PluginCapability::ReleaseFetching)
        );
        assert!(
            DESCRIPTOR
                .capabilities
                .contains(&PluginCapability::UpdateExecution)
        );
        assert!(
            DESCRIPTOR
                .capabilities
                .contains(&PluginCapability::ConfigTest)
        );
        assert!(
            !DESCRIPTOR
                .capabilities
                .contains(&PluginCapability::RefreshPackageIndex)
        );
    }

    #[test]
    fn descriptor_has_expected_roles() {
        assert!(DESCRIPTOR.roles.discoverer.is_some());
        assert!(DESCRIPTOR.roles.version_detector.is_some());
        assert!(DESCRIPTOR.roles.release_fetcher.is_some());
        assert!(DESCRIPTOR.roles.update_executor.is_some());
        assert!(DESCRIPTOR.roles.package_indexer.is_none());
        assert!(DESCRIPTOR.roles.lifecycle_hook.is_none());
    }

    #[test]
    fn descriptor_release_fetcher_is_controller_only() {
        let slot = DESCRIPTOR.roles.release_fetcher.as_ref().unwrap();
        assert!(slot.host_requirements.controller_only);
    }

    // ── required_sudo_commands ────────────────────────────────────────────────

    #[test]
    fn npm_plugin_required_sudo_commands() {
        let entries = NpmPlugin::required_sudo_commands(&serde_json::json!({}));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].command, "npm");
        assert!(!entries[0].needs_setenv);
        assert!(entries[0].helper_script.is_none());
        assert_eq!(entries[0].args_suffix.as_deref(), Some("install -g *"));
    }

    // ── detect_host_compatibility (via discovery module, tested here for convenience)

    #[tokio::test]
    async fn detect_host_compatibility_compatible_when_which_exits_zero() {
        use uptrakit_plugin_infrastructure_core::Discoverer;
        let plugin = NpmPlugin::new(
            NpmConfig::default(),
            test_runtime_with_executor(FixedOutputExecutor::new("", 0)),
        )
        .expect("create");
        let result = plugin.detect_host_compatibility().await.expect("ok");
        assert_eq!(
            result,
            uptrakit_plugin_infrastructure_core::HostCompatibility::Compatible
        );
    }

    #[tokio::test]
    async fn detect_host_compatibility_incompatible_when_which_exits_nonzero() {
        use uptrakit_plugin_infrastructure_core::Discoverer;
        let plugin = NpmPlugin::new(
            NpmConfig::default(),
            test_runtime_with_executor(FixedOutputExecutor::new("", 1)),
        )
        .expect("create");
        let result = plugin.detect_host_compatibility().await.expect("ok");
        match result {
            uptrakit_plugin_infrastructure_core::HostCompatibility::Incompatible(msg) => {
                assert_eq!(msg, "npm not found");
            }
            uptrakit_plugin_infrastructure_core::HostCompatibility::Compatible => {
                panic!("expected Incompatible")
            }
            _ => panic!("unexpected HostCompatibility variant"),
        }
    }
}
