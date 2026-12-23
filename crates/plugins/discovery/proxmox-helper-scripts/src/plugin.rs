use std::sync::Arc;

use async_trait::async_trait;
use rootcause::prelude::*;
use uptrakit_plugin_infrastructure_core::command::{CommandExecutor, CommandSpec};
use uptrakit_plugin_infrastructure_core::{
    BodyReadError, ConfigModel, ConfigTestKind, DiscoveredSoftware, DiscoveryTarget,
    HostCompatibility, HostRequirements, HostRuntime, PluginError, PluginFamily,
    PluginHttpClientConfig, PluginRole, SsrfMode, SudoCommandEntry, SudoHelperScript,
    build_plugin_http_client, declare_plugin, execute_with_stderr, output_unless_absent,
    plugin_ids, read_text_capped,
};

use crate::config::ProxmoxHelperScriptsConfig;
use crate::discovery::{
    UPDATE_SCRIPT_PATH, analyze_phs_script, extract_apt_package_candidates, extract_npm_package,
    parse_phs_scripts, parse_version_file, slug_to_display_name,
};

/// Absolute path where the PHS version helper script is installed on managed hosts.
///
/// This path is used both for the sudoers entry and as the command in the Shell
/// plugin's `version_command` config. It is installed during host bootstrap by the
/// sudoers generation machinery via [`SudoHelperScript`].
const PHS_VERSION_HELPER_PATH: &str = "/usr/local/bin/uptrakit-phs-version";

/// Content of the PHS version helper script, embedded at compile time.
///
/// The script validates its slug argument (must be `[a-z0-9][a-z0-9-]*`) before
/// reading `/root/.<slug>`, providing argument-level restriction that sudoers
/// wildcards cannot express safely (sudoers `*` matches `/`, making path-based
/// wildcard restrictions ineffective).
const PHS_VERSION_HELPER_CONTENT: &str = include_str!("phs_version.sh");

/// Whether a stderr line comes from the PHS version helper that ran as root:
/// from its own checks, or from its `cat` of a file that does not exist. A
/// `cat` without permission did not run as root. Only a helper from an earlier
/// release exits 1 with a message of `cat`; the current one exits 3 for each
/// failure that says nothing about the version file.
fn is_helper_message(line: &str) -> bool {
    line.starts_with("uptrakit-phs-version: ")
        || (line.starts_with("cat: ") && !line.contains("Permission denied"))
}

/// Shell command to detect the installed version of a GitHub-managed PHS app.
///
/// PHS scripts execute via `pct exec` as root and write their version files
/// under `/root/.<slug>`. This command calls the dedicated helper script
/// (`uptrakit-phs-version`) which validates the slug before accessing the file,
/// preventing any path traversal.
///
/// `sudo` is embedded in the command string because the Shell plugin executes
/// version commands through [`CommandSpec::shell`], which does not support the
/// `.privileged()` flag — shell commands must handle their own privilege
/// escalation. The corresponding sudoers entry is:
///
/// ```text
/// uptrakit ALL=(root) NOPASSWD: /usr/local/bin/uptrakit-phs-version
/// ```
///
/// `{package_identifier}` is the PHS slug (shell-escaped at runtime by the
/// Shell plugin's `detect_installed_version()` implementation).
const PHS_DETECT_VERSION_CMD: &str =
    "sudo /usr/local/bin/uptrakit-phs-version {package_identifier}";

/// Install command for PHS-managed apps.
///
/// Runs `/usr/bin/update` with `PHS_SILENT=1` to suppress interactive whiptail
/// dialogs and `TERM=xterm` so that terminal commands (e.g. `clear`) succeed
/// over a PTY-backed SSH channel. The Shell plugin config carries
/// `"prefer_interactive": true`, so the controller allocates a PTY for this
/// command by default, making `/dev/tty` available for prompts that
/// `PHS_SILENT=1` does not suppress (e.g. the low-storage warning
/// `read -r prompt < /dev/tty`).
///
/// `sudo` is embedded in the command string because the Shell plugin executes
/// update commands through [`CommandSpec::shell`], which does not support the
/// `.privileged()` flag — shell commands must handle their own privilege
/// escalation. The inline `NAME=VALUE` assignments are accepted by sudo because
/// the corresponding sudoers entry carries `SETENV:`:
///
/// ```text
/// uptrakit ALL=(root) NOPASSWD: SETENV: /usr/bin/update
/// ```
const PHS_INSTALL_CMD: &str = "sudo PHS_SILENT=1 TERM=xterm /usr/bin/update";

/// The `tag_strip_prefix` baked into the shared PHS fetch profiles. The D7
/// synthesis condition compares the inferred series prefix against this —
/// keep the profile JSON and the comparison reading the same const.
const PHS_TAG_STRIP_PREFIX: &str = "v";

/// Cap for remote text fetches. Upstream JSON is ~100s of KiB; 1 MiB is
/// generous headroom while bounding a hostile server.
const MAX_FETCH_TEXT_BYTES: usize = 1024 * 1024;

/// Plugin for Proxmox Helper Scripts (discovery-only).
///
/// Discovers PHS-managed software by:
/// 1. Reading `/usr/bin/update` and parsing CT script URLs from it.
/// 2. Fetching each CT script from `raw.githubusercontent.com` and analysing it
///    to determine whether the app is GitHub-managed or APT-managed.
/// 3. Emitting `DiscoveredSoftware` items with structured `targets` that tell
///    the controller exactly which plugin configs to create:
///    - GitHub-managed -> two `DiscoveryTarget`s: one `GithubReleases`
///      (FetchReleases only, with `owner/repo` as `package_identifier`) and
///      one `Shell` (DetectVersion + ExecuteUpdate using PHS conventions).
///    - Codeberg-managed -> two `DiscoveryTarget`s: one `ReleasesForgejo`
///      (FetchReleases only, `api_base_url = "https://codeberg.org"`) and
///      one `Shell` (DetectVersion + ExecuteUpdate using PHS conventions).
///    - npm-managed -> two `DiscoveryTarget`s: one `PackageManagerNpm`
///      (DetectVersion + FetchReleases) and one `Shell` (ExecuteUpdate only,
///      using the PHS `/usr/bin/update` script).
///    - APT-managed -> two `DiscoveryTarget`s: one `PackageManagerApt`
///      (DetectVersion + FetchReleases) and one `Shell` (ExecuteUpdate only,
///      using the PHS `/usr/bin/update` script).
///
/// The controller processes targets generically without any PHS-specific logic.
pub struct ProxmoxHelperScriptsPlugin {
    _config: ProxmoxHelperScriptsConfig,
    executor: Arc<dyn CommandExecutor>,
    client: reqwest::Client,
}

/// Outcome of fetching a URL, distinguishing a definitive 404 (the script
/// does not exist at its source — skippable, spec D5/D6) from every other
/// failure (abort discovery to avoid a partial snapshot).
enum FetchOutcome {
    /// 2xx response with body.
    Ok(String),
    /// Definitive HTTP 404.
    NotFound,
    /// Network error, non-404 HTTP error, or body read error.
    Err(FetchError),
}

/// Why a fetch failed, keeping the failure typed (and the underlying
/// error as the error source) instead of flattening it into a
/// message string at the point of failure. Rendered into
/// [`PluginError::PluginInternal`] only at the `bail!` sites in
/// `discover_software`; because that variant carries a `String`, each message
/// restates its source so no detail is lost when the chain is collapsed.
#[derive(Debug, thiserror::Error)]
enum FetchError {
    /// The request never produced a response (DNS, connect, TLS, timeout).
    #[error("request failed: {0}")]
    Request(#[source] reqwest::Error),
    /// A response arrived carrying a non-success, non-404 status.
    #[error("HTTP status {0}")]
    Status(reqwest::StatusCode),
    /// The response arrived but its body could not be read as text
    /// (network failure or over the fetch cap).
    #[error("body read failed: {0}")]
    Body(rootcause::Report<BodyReadError>),
}

/// Which forge hosts the release-fetch target for a PHS item.
enum ForgeHost {
    GitHub,
    Codeberg,
}

impl ProxmoxHelperScriptsPlugin {
    /// Create a new Proxmox Helper Scripts plugin.
    ///
    /// The HTTP client is built synchronously. `reqwest::Client::builder().build()`
    /// does not perform I/O — it only configures the client.
    pub fn new(
        config: ProxmoxHelperScriptsConfig,
        runtime: Arc<dyn HostRuntime>,
    ) -> std::result::Result<Self, String> {
        let executor = runtime.executor();

        let client = build_plugin_http_client(PluginHttpClientConfig {
            user_agent: concat!(
                "uptrakit-plugin-discovery-proxmox-helper-scripts/",
                env!("CARGO_PKG_VERSION")
            ),
            ssrf_mode: SsrfMode::Strict,
            ..Default::default()
        })
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;

        Ok(Self {
            _config: config,
            executor,
            client,
        })
    }

    /// Fetch the body of a URL as text.
    async fn fetch_text(&self, url: &str) -> FetchOutcome {
        let response = match self.client.get(url).send().await {
            Ok(r) => r,
            Err(e) => return FetchOutcome::Err(FetchError::Request(e)),
        };
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            // debug, not warn: the call sites own the user-facing WARN (they
            // have the slug); a warn here would double-log every 404.
            tracing::debug!(url, "HTTP 404 from source");
            return FetchOutcome::NotFound;
        }
        if !status.is_success() {
            tracing::warn!(url, status = %status, "HTTP fetch failed");
            return FetchOutcome::Err(FetchError::Status(status));
        }
        match read_text_capped(response, MAX_FETCH_TEXT_BYTES).await {
            Ok(body) => FetchOutcome::Ok(body),
            Err(e) => {
                if matches!(e.current_context(), BodyReadError::TooLarge { .. }) {
                    tracing::warn!(
                        url,
                        limit = MAX_FETCH_TEXT_BYTES,
                        "response body exceeded the fetch cap"
                    );
                }
                FetchOutcome::Err(FetchError::Body(e))
            }
        }
    }

    /// Privileged fallback read of the update entrypoint.
    ///
    /// The command form must stay token-for-token identical to the sudoers
    /// grant from `required_sudo_commands` (`cat /usr/bin/update`, no shell
    /// wrapper), or sudo rejects it.
    async fn read_update_script_privileged(
        &self,
        unprivileged_exit: i32,
    ) -> uptrakit_plugin_infrastructure_core::Result<String> {
        tracing::debug!(
            unprivileged_exit,
            "update script present but unreadable; retrying read with privilege"
        );
        match self
            .executor
            .execute_quiet(&CommandSpec::exec("cat", [UPDATE_SCRIPT_PATH.to_string()]).privileged())
            .await
        {
            Ok(out) if out.exit_code == 0 => Ok(out.output),
            Ok(out) => bail!(PluginError::PluginInternal(format!(
                "failed to read {UPDATE_SCRIPT_PATH} (unprivileged exit \
                 {unprivileged_exit}, privileged exit {})",
                out.exit_code
            ))),
            Err(e) => Err(uptrakit_plugin_infrastructure_core::command_error(
                &format!(
                    "failed to read {UPDATE_SCRIPT_PATH} (unprivileged exit \
                     {unprivileged_exit})"
                ),
                e,
            )),
        }
    }

    /// Run the PHS version helper script with `version_file_basename`.
    ///
    /// The helper script (`uptrakit-phs-version`) validates the argument before
    /// reading `/root/.<version_file_basename>`, so this call is both correct
    /// and safe — no path traversal is possible.
    ///
    /// The `version_file_basename` is normally the container slug, but for apps
    /// where the `check_for_gh_release` key differs from the slug (e.g.
    /// Paperless-ngx uses key `"paperless"` for slug `"paperless-ngx"`), it
    /// must be the key instead.
    ///
    /// Returns the installed version string, or `None` if the helper is not
    /// installed, the version file does not exist, or the output is unparseable.
    ///
    /// # Errors
    /// A helper call that did not finish, and a call that never ran the helper
    /// as root although the helper is installed. `sudo -n` exits 1 when it
    /// refuses a command, and the helper exits 1 when there is no version file,
    /// so the message on stderr tells them apart.
    async fn phs_version(
        &self,
        version_file_basename: &str,
    ) -> uptrakit_plugin_infrastructure_core::Result<Option<String>> {
        const CONTEXT: &str = "PHS version helper failed";
        let spec = CommandSpec::exec(PHS_VERSION_HELPER_PATH, [version_file_basename.to_string()])
            .privileged();
        let (result, stderr) = execute_with_stderr(self.executor.as_ref(), &spec).await;
        if let Some(output) = output_unless_absent(CONTEXT, result)? {
            return Ok(parse_version_file(&output.output).map(String::from));
        }
        if stderr.iter().any(|line| is_helper_message(line)) {
            return Ok(None);
        }
        let installed = self
            .executor
            .execute_quiet(&CommandSpec::exec(
                "test",
                ["-e", PHS_VERSION_HELPER_PATH].map(String::from),
            ))
            .await;
        if output_unless_absent("check for the PHS version helper failed", installed)?.is_none() {
            return Ok(None);
        }
        bail!(PluginError::PluginInternal(format!(
            "{CONTEXT}: {PHS_VERSION_HELPER_PATH} is installed, but the agent cannot run it as root: {}",
            stderr.join("; ")
        )))
    }

    /// Run `dpkg-query` to detect the installed version of a Debian package.
    /// Returns `None` if the package is not installed (exit 1) or `dpkg-query`
    /// is missing. Any other failure is an error.
    async fn dpkg_version(
        &self,
        apt_package: &str,
    ) -> uptrakit_plugin_infrastructure_core::Result<Option<String>> {
        let result = self
            .executor
            .execute_quiet(&CommandSpec::exec(
                "dpkg-query",
                [
                    "-W".to_string(),
                    "-f=${Version}".to_string(),
                    apt_package.to_string(),
                ],
            ))
            .await;
        let output = output_unless_absent("dpkg-query failed", result)?;
        Ok(output
            .map(|output| output.output.trim().to_string())
            .filter(|version| !version.is_empty()))
    }

    /// Build the per-item outputs for a forge-managed PHS item from one
    /// tag-series inference: the bare `installed_version`, the inferred
    /// series prefix (for logging), and the fetch + shell targets whose
    /// overrides both derive from that same prefix (spec D5/D7). No match
    /// keeps everything verbatim with no overrides.
    fn forge_item_outputs(
        forge: ForgeHost,
        owner: &str,
        repo: &str,
        version_file_basename: Option<&str>,
        raw_version: String,
    ) -> (Option<String>, String, Vec<DiscoveryTarget>) {
        let (series_prefix, installed_version) =
            crate::tag_series::normalize_installed_version(raw_version);
        let prefix = series_prefix.as_deref();
        let fetch_target = match forge {
            ForgeHost::GitHub => Self::github_fetch_target(owner, repo, prefix),
            ForgeHost::Codeberg => Self::codeberg_fetch_target(owner, repo, prefix),
        };
        let targets = vec![
            fetch_target,
            Self::phs_shell_target(version_file_basename, prefix),
        ];
        (series_prefix, installed_version, targets)
    }

    /// Build a `DiscoveryTarget` for the GitHub releases role.
    ///
    /// The plugin config carries only GitHub-level settings (no `owner`/`repo`).
    /// The `owner/repo` pair is expressed as the `package_identifier` override
    /// so the controller routes release queries to the right repo while sharing
    /// a single plugin config instance across all tracked GitHub repos.
    ///
    /// When `tag_prefix` carries a non-empty inferred series prefix other than
    /// plain `v`, it is synthesized into a per-item `tag_prefix` config_override
    /// (D7). The filter is literal — if upstream later changes its tag
    /// convention it silently matches no new releases until the override is
    /// cleared.
    fn github_fetch_target(owner: &str, repo: &str, tag_prefix: Option<&str>) -> DiscoveryTarget {
        // D7: tag_prefix is a filter with a hard-error failure mode, so it is
        // synthesized only when the inferred prefix adds series information —
        // non-empty and not the plain "v" the profile already strips.
        let config_override = tag_prefix
            .filter(|p| !p.is_empty() && *p != PHS_TAG_STRIP_PREFIX)
            .map(|p| serde_json::json!({ "tag_prefix": p }));
        DiscoveryTarget {
            plugin_type: plugin_ids::RELEASES_GITHUB.clone(),
            plugin_config: serde_json::json!({
                "tag_strip_prefix": PHS_TAG_STRIP_PREFIX,
                "include_prereleases": false,
                "asset_patterns": [],
            }),
            plugin_config_name: "GitHub Releases".to_string(),
            roles: vec![PluginRole::FetchReleases],
            package_identifier: Some(format!("{owner}/{repo}")),
            config_override,
            execution_site: None,
        }
    }

    /// Build a `DiscoveryTarget` for a Codeberg-hosted release.
    ///
    /// PHS scripts use `check_for_codeberg_release` / `CODEBERG_REPO=` to track
    /// releases on [Codeberg](https://codeberg.org), which runs the Forgejo
    /// platform. The underlying plugin type is `RELEASES_FORGEJO`
    /// with `api_base_url` hardcoded to `https://codeberg.org`.
    ///
    /// The `owner/repo` pair is expressed as the `package_identifier` override
    /// so the controller routes release queries to the right repo while sharing
    /// a single plugin config instance across all tracked Codeberg repositories.
    ///
    /// When `tag_prefix` carries a non-empty inferred series prefix other than
    /// plain `v`, it is synthesized into a per-item `tag_prefix` config_override
    /// (D7). The filter is literal — if upstream later changes its tag
    /// convention it silently matches no new releases until the override is
    /// cleared.
    fn codeberg_fetch_target(owner: &str, repo: &str, tag_prefix: Option<&str>) -> DiscoveryTarget {
        // D7: tag_prefix is a filter with a hard-error failure mode, so it is
        // synthesized only when the inferred prefix adds series information —
        // non-empty and not the plain "v" the profile already strips.
        let config_override = tag_prefix
            .filter(|p| !p.is_empty() && *p != PHS_TAG_STRIP_PREFIX)
            .map(|p| serde_json::json!({ "tag_prefix": p }));
        DiscoveryTarget {
            plugin_type: plugin_ids::RELEASES_FORGEJO.clone(),
            plugin_config: serde_json::json!({
                "api_base_url": "https://codeberg.org",
                "tag_strip_prefix": PHS_TAG_STRIP_PREFIX,
                "include_prereleases": false,
                "asset_patterns": [],
            }),
            plugin_config_name: "Codeberg Releases".to_string(),
            roles: vec![PluginRole::FetchReleases],
            package_identifier: Some(format!("{owner}/{repo}")),
            config_override,
            execution_site: None,
        }
    }

    /// Build a `DiscoveryTarget` for the Shell plugin covering both
    /// `DetectVersion` and `ExecuteUpdate` using PHS conventions.
    ///
    /// When `version_file_basename` is `Some`, it is set as the
    /// `package_identifier` override on the target. The Shell plugin expands
    /// `{package_identifier}` in the `version_command` at runtime, so the
    /// helper script will be invoked as:
    ///
    /// ```text
    /// sudo /usr/local/bin/uptrakit-phs-version <version_file_basename>
    /// ```
    ///
    /// which reads `/root/.<version_file_basename>` — the correct version file
    /// for apps like Paperless-ngx where the `check_for_gh_release` key
    /// (`"paperless"`) differs from the container slug (`"paperless-ngx"`).
    ///
    /// When `None`, `{package_identifier}` resolves to the software item's own
    /// `package_identifier` (the container slug), which is correct for the
    /// common case where key == slug.
    ///
    /// `version_strip_prefix` is a new per-item config override: any
    /// non-empty inferred prefix is synthesized (D7 strip-only, no filter
    /// risk); `None`/empty synthesizes nothing.
    fn phs_shell_target(
        version_file_basename: Option<&str>,
        version_strip_prefix: Option<&str>,
    ) -> DiscoveryTarget {
        // D7: version_strip_prefix only normalizes (no filter risk), so any
        // non-empty inferred prefix is synthesized — including a bare "v".
        let config_override = version_strip_prefix
            .filter(|p| !p.is_empty())
            .map(|p| serde_json::json!({ "version_strip_prefix": p }));
        DiscoveryTarget {
            plugin_type: plugin_ids::GENERIC_SHELL.clone(),
            plugin_config: serde_json::json!({
                "version_command": PHS_DETECT_VERSION_CMD,
                "update_command": PHS_INSTALL_CMD,
                "prefer_interactive": true,
            }),
            plugin_config_name: "PHS Shell".to_string(),
            roles: vec![PluginRole::DetectVersion, PluginRole::ExecuteUpdate],
            package_identifier: version_file_basename.map(str::to_string),
            config_override,
            execution_site: None,
        }
    }

    /// Build a `DiscoveryTarget` for an npm-managed PHS app.
    ///
    /// Covers `DetectVersion` and `FetchReleases` only — updates are always
    /// performed via the PHS `/usr/bin/update` script (see
    /// [`phs_update_only_target`](Self::phs_update_only_target)).
    fn npm_target(package: &str) -> DiscoveryTarget {
        DiscoveryTarget {
            plugin_type: plugin_ids::PACKAGE_MANAGER_NPM.clone(),
            plugin_config: serde_json::json!({}),
            plugin_config_name: "NPM (auto)".to_string(),
            roles: vec![PluginRole::DetectVersion, PluginRole::FetchReleases],
            package_identifier: Some(package.to_string()),
            config_override: None,
            execution_site: None,
        }
    }

    /// Run `npm list -g <package> --depth=0 --json` to detect the installed
    /// version of a globally-installed npm package.
    ///
    /// Returns the version string, or `None` if the package is not installed
    /// (exit 1) or npm is missing. Any other failure is an error, also output
    /// that is not JSON.
    async fn npm_global_version(
        &self,
        package: &str,
    ) -> uptrakit_plugin_infrastructure_core::Result<Option<String>> {
        let result = self
            .executor
            .execute_quiet(&CommandSpec::exec(
                "npm",
                [
                    "list".to_string(),
                    "-g".to_string(),
                    package.to_string(),
                    "--depth=0".to_string(),
                    "--json".to_string(),
                ],
            ))
            .await;
        let output = output_unless_absent("npm list failed", result)?;
        match output {
            Some(output) => parse_npm_list_version(&output.output, package),
            None => Ok(None),
        }
    }

    /// Build a `DiscoveryTarget` for an APT-managed PHS app.
    ///
    /// Covers `DetectVersion` and `FetchReleases` only — updates are always
    /// performed via the PHS `/usr/bin/update` script (see
    /// [`phs_update_only_target`](Self::phs_update_only_target)).
    fn apt_target() -> DiscoveryTarget {
        DiscoveryTarget {
            plugin_type: plugin_ids::PACKAGE_MANAGER_APT.clone(),
            plugin_config: serde_json::json!({}),
            plugin_config_name: "APT (auto)".to_string(),
            roles: vec![PluginRole::DetectVersion, PluginRole::FetchReleases],
            package_identifier: None,
            config_override: None,
            execution_site: None,
        }
    }

    /// Build a `DiscoveryTarget` for the PHS update-only Shell role.
    ///
    /// This target carries **only** `ExecuteUpdate` and uses the same PHS Shell
    /// config as [`phs_shell_target`](Self::phs_shell_target) (both
    /// `version_command` and `update_command` are present so the controller's
    /// find-or-create deduplicates against the config used by GitHub/Codeberg
    /// items). The `package_identifier` is always `None` — the software item's
    /// own identifier (the container slug or package name) is used at runtime.
    ///
    /// This is emitted alongside npm/APT targets so that all PHS-discovered
    /// items use `/usr/bin/update` for updates, regardless of their upstream
    /// package manager.
    fn phs_update_only_target() -> DiscoveryTarget {
        DiscoveryTarget {
            plugin_type: plugin_ids::GENERIC_SHELL.clone(),
            plugin_config: serde_json::json!({
                "version_command": PHS_DETECT_VERSION_CMD,
                "update_command": PHS_INSTALL_CMD,
                "prefer_interactive": true,
            }),
            plugin_config_name: "PHS Shell".to_string(),
            roles: vec![PluginRole::ExecuteUpdate],
            package_identifier: None,
            config_override: None,
            execution_site: None,
        }
    }

    /// Sudo commands required by this plugin.
    ///
    /// This is a static function taking the serialized config (not `&self`)
    /// because the descriptor stores it as a function pointer.
    pub fn required_sudo_commands(_config: &serde_json::Value) -> Vec<SudoCommandEntry> {
        vec![
            SudoCommandEntry::new(
                "uptrakit-phs-version",
                "Reads /root/.<slug> for PHS version detection; the helper script \
                    validates the slug argument to prevent path traversal",
            )
            .with_helper_script(SudoHelperScript::new(
                PHS_VERSION_HELPER_PATH,
                PHS_VERSION_HELPER_CONTENT,
            )),
            SudoCommandEntry::new(
                "update",
                "Runs /usr/bin/update with PHS_SILENT=1 and TERM=xterm for \
                    PHS container updates over a PTY; SETENV: is required so the agent \
                    can pass the env vars inline in the sudo call",
            )
            .with_setenv(),
            SudoCommandEntry::new(
                "cat",
                "Reads /usr/bin/update when the PHS update entrypoint is installed \
                    without world-read permission (the new-format installer writes it \
                    0711 root:root); the fixed argument restricts the grant to exactly \
                    this file",
            )
            .with_args_suffix(UPDATE_SCRIPT_PATH)
            .with_root_backstop(uptrakit_plugin_infrastructure_core::SUDO_REFRESH_BACKSTOP),
        ]
    }
}

// ── declare_plugin! ──────────────────────────────────────────────────────

declare_plugin!(ProxmoxHelperScriptsPlugin, ProxmoxHelperScriptsConfig, "discovery.proxmox-helper-scripts", {
    display_name: "Proxmox Helper Scripts",
    family: PluginFamily::Software,
    config_model: ConfigModel::PluginConfig,
    host_requirements: HostRequirements::POSIX,
    config_test: [ConfigTestKind::VersionDetection],
    roles: [Discoverer],
    sudo: ProxmoxHelperScriptsPlugin::required_sudo_commands,
});

/// Sentinel exit code emitted by [`READ_UPDATE_SCRIPT`] when the PHS update
/// script is absent (legitimate empty on non-PHS hosts). Any other non-zero
/// exit means the file exists but could not be read (an error).
const UPDATE_SCRIPT_ABSENT_EXIT: i32 = 44;

// ── Discoverer implementation ────────────────────────────────────────────

#[async_trait]
impl uptrakit_plugin_infrastructure_core::Discoverer for ProxmoxHelperScriptsPlugin {
    #[tracing::instrument(skip_all)]
    async fn discover_software(
        &self,
    ) -> uptrakit_plugin_infrastructure_core::Result<Vec<DiscoveredSoftware>> {
        tracing::debug!("reading PHS update script from {UPDATE_SCRIPT_PATH}");

        // Single-command absent-vs-unreadable discrimination via a sentinel exit
        // code: the shell exits `44` when the file is absent (legitimate empty on
        // non-PHS hosts) and streams its content otherwise. Any other non-zero
        // exit means the file exists but is unreadable — an error, not empty.
        // `UPDATE_SCRIPT_PATH` is a trusted compile-time constant, so embedding it
        // in the script body carries no injection risk.
        let read_script = format!(
            r#"f="{UPDATE_SCRIPT_PATH}"; if [ ! -f "$f" ]; then exit {UPDATE_SCRIPT_ABSENT_EXIT}; fi; cat -- "$f""#
        );
        let update_content = match self
            .executor
            .execute_quiet(&CommandSpec::exec("sh", ["-c".to_string(), read_script]))
            .await
        {
            Ok(out) if out.exit_code == 0 => out.output,
            Ok(out) if out.exit_code == UPDATE_SCRIPT_ABSENT_EXIT => {
                tracing::debug!("no PHS update script found at {UPDATE_SCRIPT_PATH}");
                return Ok(vec![]);
            }
            Ok(out) => self.read_update_script_privileged(out.exit_code).await?,
            Err(e) => {
                let uptrakit_command::CommandError::CommandFailed(c) = e.current_context() else {
                    return Err(uptrakit_plugin_infrastructure_core::command_error(
                        &format!("failed to read {UPDATE_SCRIPT_PATH}"),
                        e,
                    ));
                };
                if *c == UPDATE_SCRIPT_ABSENT_EXIT {
                    tracing::debug!("no PHS update script found at {UPDATE_SCRIPT_PATH}");
                    return Ok(vec![]);
                }
                self.read_update_script_privileged(*c).await?
            }
        };

        let scripts = parse_phs_scripts(&update_content);
        if scripts.is_empty() {
            tracing::debug!("no PHS script references found in {UPDATE_SCRIPT_PATH}");
            return Ok(vec![]);
        }

        let mut discovered = Vec::new();

        for script in &scripts {
            // Fetch CT script body. A definitive 404 means the slug vanished
            // upstream (script churn) — skip it; anything else aborts the run
            // to avoid a partial snapshot.
            let body = match self.fetch_text(&script.script_url).await {
                FetchOutcome::Ok(body) => body,
                FetchOutcome::NotFound => {
                    // "not found", not "gone": the slug may never have existed
                    // at this source (e.g. /usr/bin/update reverted upstream).
                    tracing::warn!(slug = %script.slug, url = %script.script_url,
                        "CT script not found at source; skipping");
                    continue;
                }
                FetchOutcome::Err(e) => {
                    bail!(PluginError::PluginInternal(format!(
                        "failed to fetch CT script {}: {e}; aborting discovery to avoid partial snapshot",
                        script.script_url
                    )))
                }
            };

            let analysis = analyze_phs_script(&script.slug, &body);
            let display_name = analysis
                .app_name
                .clone()
                .unwrap_or_else(|| slug_to_display_name(&script.slug));

            if let (Some(owner), Some(repo)) = (&analysis.github_owner, &analysis.github_repo) {
                // GitHub-managed: read version via the helper script.
                // Use the version file basename from the analysis (which may differ
                // from the slug when the check_for_gh_release key differs, e.g.
                // Paperless-ngx uses key "paperless" -> /root/.paperless).
                let vfb = analysis
                    .version_file_basename
                    .as_deref()
                    .unwrap_or(&script.slug);
                let Some(installed_version) = self.phs_version(vfb).await? else {
                    tracing::debug!(slug = %script.slug,
                        "PHS version helper absent or version file absent; skipping GitHub item");
                    continue;
                };

                let (series_prefix, installed_version, targets) = Self::forge_item_outputs(
                    ForgeHost::GitHub,
                    owner,
                    repo,
                    analysis.version_file_basename.as_deref(),
                    installed_version,
                );

                tracing::debug!(
                    slug = %script.slug,
                    display_name = %display_name,
                    version_file_basename = %vfb,
                    version = %installed_version,
                    series_prefix = ?series_prefix,
                    owner = %owner,
                    repo = %repo,
                    "discovered GitHub-managed PHS software"
                );

                discovered.push(DiscoveredSoftware {
                    package_identifier: script.slug.clone(),
                    name: display_name,
                    installed_version,
                    targets,
                    extra: None,
                    qualifier: None,
                    plugin_package_identifier: None,
                    featured: true,
                    installed_display_version: None,
                });
            } else if let (Some(owner), Some(repo)) =
                (&analysis.codeberg_owner, &analysis.codeberg_repo)
            {
                // Codeberg-managed: read version via the same PHS helper script.
                let vfb = analysis
                    .version_file_basename
                    .as_deref()
                    .unwrap_or(&script.slug);
                let Some(installed_version) = self.phs_version(vfb).await? else {
                    tracing::debug!(slug = %script.slug,
                        "PHS version helper absent or version file absent; skipping Codeberg item");
                    continue;
                };

                let (series_prefix, installed_version, targets) = Self::forge_item_outputs(
                    ForgeHost::Codeberg,
                    owner,
                    repo,
                    analysis.version_file_basename.as_deref(),
                    installed_version,
                );

                tracing::debug!(
                    slug = %script.slug,
                    display_name = %display_name,
                    version_file_basename = %vfb,
                    version = %installed_version,
                    series_prefix = ?series_prefix,
                    owner = %owner,
                    repo = %repo,
                    "discovered Codeberg-managed PHS software"
                );

                discovered.push(DiscoveredSoftware {
                    package_identifier: script.slug.clone(),
                    name: display_name,
                    installed_version,
                    targets,
                    extra: None,
                    qualifier: None,
                    plugin_package_identifier: None,
                    featured: true,
                    installed_display_version: None,
                });
            } else if let Some(ref npm_pkg) = analysis.npm_package {
                // npm-managed: verify installed via `npm list -g`.
                let Some(installed_version) = self.npm_global_version(npm_pkg).await? else {
                    tracing::debug!(slug = %script.slug, package = %npm_pkg,
                        "npm package not installed globally; skipping");
                    continue;
                };

                tracing::debug!(
                    slug = %script.slug,
                    display_name = %display_name,
                    package = %npm_pkg,
                    version = %installed_version,
                    "discovered npm-managed PHS software"
                );

                discovered.push(DiscoveredSoftware {
                    package_identifier: npm_pkg.clone(),
                    name: display_name,
                    installed_version,
                    targets: vec![Self::npm_target(npm_pkg), Self::phs_update_only_target()],
                    extra: None,
                    qualifier: None,
                    plugin_package_identifier: None,
                    featured: true,
                    installed_display_version: None,
                });
            } else if let Some(ref apt_pkg) = analysis.apt_package {
                // APT direct: verify installed via dpkg-query.
                let Some(installed_version) = self.dpkg_version(apt_pkg).await? else {
                    tracing::debug!(slug = %script.slug, package = %apt_pkg,
                        "APT package not installed; skipping");
                    continue;
                };

                tracing::debug!(
                    slug = %script.slug,
                    display_name = %display_name,
                    package = %apt_pkg,
                    version = %installed_version,
                    "discovered APT-managed PHS software"
                );

                discovered.push(DiscoveredSoftware {
                    package_identifier: apt_pkg.clone(),
                    name: display_name,
                    installed_version,
                    targets: vec![Self::apt_target(), Self::phs_update_only_target()],
                    extra: None,
                    qualifier: None,
                    plugin_package_identifier: None,
                    featured: true,
                    installed_display_version: None,
                });
            } else {
                // Neither -- try install-script fallback.
                let install_url = script.source.install_url(&script.slug);
                let install_body = match self.fetch_text(&install_url).await {
                    FetchOutcome::Ok(body) => body,
                    FetchOutcome::NotFound => {
                        // tteck-era scripts have no install sibling (spec D6):
                        // a permanent 404, not an error.
                        tracing::warn!(slug = %script.slug, url = %install_url,
                            "install script not present at source; skipping");
                        continue;
                    }
                    FetchOutcome::Err(e) => {
                        bail!(PluginError::PluginInternal(format!(
                            "install-script fetch failed for {}: {e}; aborting discovery to avoid partial snapshot",
                            script.slug
                        )))
                    }
                };

                // Some apps (e.g. n8n) do not reference npm in their CT script
                // but do install via `npm install -g <pkg>` in the install script.
                // Try npm detection first so these are discovered as npm-managed
                // rather than being incorrectly skipped or classified as APT.
                if let Some(npm_pkg) = extract_npm_package(&install_body) {
                    let Some(installed_version) = self.npm_global_version(&npm_pkg).await? else {
                        tracing::debug!(slug = %script.slug, package = %npm_pkg,
                            "npm package not installed globally; skipping");
                        continue;
                    };

                    tracing::debug!(
                        slug = %script.slug,
                        display_name = %display_name,
                        package = %npm_pkg,
                        version = %installed_version,
                        "discovered install-script npm-managed PHS software"
                    );

                    discovered.push(DiscoveredSoftware {
                        package_identifier: npm_pkg.clone(),
                        name: display_name,
                        installed_version,
                        targets: vec![Self::npm_target(&npm_pkg), Self::phs_update_only_target()],
                        extra: None,
                        qualifier: None,
                        plugin_package_identifier: None,
                        featured: true,
                        installed_display_version: None,
                    });
                    continue;
                }

                let candidates = extract_apt_package_candidates(&install_body);
                if candidates.is_empty() {
                    tracing::warn!(
                        slug = %script.slug,
                        "no APT candidates from install script; skipping"
                    );
                    continue;
                }

                let mut found_any = false;
                for candidate in &candidates {
                    let Some(installed_version) = self.dpkg_version(candidate).await? else {
                        continue;
                    };

                    tracing::debug!(
                        slug = %script.slug,
                        display_name = %display_name,
                        package = %candidate,
                        version = %installed_version,
                        "discovered install-script fallback PHS software"
                    );

                    discovered.push(DiscoveredSoftware {
                        package_identifier: candidate.clone(),
                        name: display_name.clone(),
                        installed_version,
                        targets: vec![Self::apt_target(), Self::phs_update_only_target()],
                        extra: None,
                        qualifier: None,
                        plugin_package_identifier: None,
                        featured: true,
                        installed_display_version: None,
                    });
                    found_any = true;
                }

                if !found_any {
                    tracing::warn!(
                        slug = %script.slug,
                        candidates = ?candidates,
                        "no install-script APT candidates are installed; skipping"
                    );
                }
            }
        }

        Ok(discovered)
    }

    #[tracing::instrument(skip_all)]
    async fn detect_host_compatibility(
        &self,
    ) -> uptrakit_plugin_infrastructure_core::Result<HostCompatibility> {
        // A Proxmox Helper Scripts host is identified by the presence of
        // `/usr/bin/update` -- the PHS update script installed on all Proxmox VE
        // nodes.  Any other system (Flatcar Linux, Ubuntu servers, macOS, ...)
        // will not have this file, so the plugin is incompatible and its helper
        // scripts must not be installed.
        match self
            .executor
            .execute_quiet(&CommandSpec::exec(
                "test",
                ["-f".to_string(), UPDATE_SCRIPT_PATH.to_string()],
            ))
            .await
        {
            Ok(_) => Ok(HostCompatibility::Compatible),
            Err(_) => Ok(HostCompatibility::Incompatible(format!(
                "PHS update script not found at {UPDATE_SCRIPT_PATH} — not a Proxmox Helper Scripts host"
            ))),
        }
    }
}

/// Version of `package` in `npm list --json` output, which has the shape
/// `{"dependencies":{"<package>":{"version":"X.Y.Z"}}}`.
///
/// # Errors
/// Output that is not JSON: npm did not work, so the package is not known to be
/// absent.
fn parse_npm_list_version(
    output: &str,
    package: &str,
) -> uptrakit_plugin_infrastructure_core::Result<Option<String>> {
    let json: serde_json::Value = serde_json::from_str(output).map_err(|e| {
        report!(PluginError::PluginInternal(format!(
            "npm list returned unparseable json output: {e}"
        )))
    })?;
    Ok(json
        .get("dependencies")
        .and_then(|dependencies| dependencies.get(package)?.get("version")?.as_str())
        .filter(|version| !version.is_empty())
        .map(str::to_string))
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "test assertions use assert!(result.is_ok()) pattern"
    )]
    use super::*;
    use uptrakit_plugin_infrastructure_core::{
        CommandMode, Discoverer, HostCapabilities, LocalCommandExecutor, PluginCapability,
        PluginMeta, StandardHostRuntime,
        testing::{RecordingExecutor, RoutedOutputExecutor},
    };

    fn test_plugin() -> ProxmoxHelperScriptsPlugin {
        let executor = Arc::new(LocalCommandExecutor) as Arc<dyn CommandExecutor>;
        let caps = HostCapabilities::default();
        let runtime = Arc::new(StandardHostRuntime::new(executor, caps)) as Arc<dyn HostRuntime>;
        ProxmoxHelperScriptsPlugin::new(ProxmoxHelperScriptsConfig::default(), runtime)
            .expect("create")
    }

    /// Test-only [`reqwest::ClientBuilder`] — the crate's single sanctioned
    /// direct-builder site. Test clients hit local/mock endpoints, so they
    /// carry no redirect or SSRF exposure.
    #[expect(
        clippy::disallowed_methods,
        reason = "test client to local/mock endpoint — no redirect or SSRF exposure"
    )]
    fn test_client_builder() -> reqwest::ClientBuilder {
        reqwest::Client::builder()
    }

    /// Test-only HTTP client.
    fn test_http_client() -> reqwest::Client {
        test_client_builder().build().expect("client")
    }

    fn test_plugin_with(
        executor: Arc<dyn CommandExecutor>,
        client: reqwest::Client,
    ) -> ProxmoxHelperScriptsPlugin {
        ProxmoxHelperScriptsPlugin {
            _config: ProxmoxHelperScriptsConfig::default(),
            executor,
            client,
        }
    }

    #[test]
    fn plugin_type_id_is_proxmox_helper_scripts() {
        let plugin = test_plugin();
        assert_eq!(
            plugin.plugin_type_id().as_str(),
            "discovery.proxmox-helper-scripts"
        );
    }

    // ── descriptor capabilities ─────────────────────────────────────────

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
                .contains(&PluginCapability::ConfigTest)
        );
    }

    // ── descriptor roles ────────────────────────────────────────────────

    #[test]
    fn descriptor_has_discoverer_role() {
        assert!(DESCRIPTOR.roles.discoverer.is_some());
        assert!(DESCRIPTOR.roles.version_detector.is_none());
        assert!(DESCRIPTOR.roles.release_fetcher.is_none());
        assert!(DESCRIPTOR.roles.package_indexer.is_none());
        assert!(DESCRIPTOR.roles.update_executor.is_none());
        assert!(DESCRIPTOR.roles.lifecycle_hook.is_none());
    }

    // ── descriptor sudo ─────────────────────────────────────────────────

    #[test]
    fn descriptor_has_sudo() {
        assert!(DESCRIPTOR.sudo.is_some());
        let cmds = (DESCRIPTOR.sudo.unwrap())(&serde_json::json!({}));
        assert_eq!(cmds.len(), 3);
    }

    // ── required_sudo_commands ───────────────────────────────────────────

    #[test]
    fn required_sudo_commands_structure() {
        let entries = ProxmoxHelperScriptsPlugin::required_sudo_commands(&serde_json::json!({}));
        assert_eq!(
            entries.len(),
            3,
            "expected three sudo entries: version helper + update + cat"
        );

        // ── Version detection helper (still uses a helper script) ─────────────
        let version_entry = entries
            .iter()
            .find(|e| e.command == "uptrakit-phs-version")
            .expect("uptrakit-phs-version sudo entry must be present");
        assert!(!version_entry.explanation.is_empty());
        assert!(
            !version_entry.needs_setenv,
            "version helper does not use env var forwarding"
        );

        let version_helper = version_entry
            .helper_script
            .as_ref()
            .expect("version sudo entry must have a helper_script");
        assert_eq!(version_helper.install_path, PHS_VERSION_HELPER_PATH);
        assert!(
            version_helper.content.contains("[!a-z0-9-]"),
            "version helper must validate slug"
        );
        assert!(
            version_helper.content.contains("/root/."),
            "version helper must read /root/.<slug>"
        );

        // ── Update — direct /usr/bin/update, no helper script ─────────────────
        let update_entry = entries
            .iter()
            .find(|e| e.command == "update")
            .expect("'update' sudo entry must be present");
        assert!(!update_entry.explanation.is_empty());
        assert!(
            update_entry.needs_setenv,
            "update entry must set needs_setenv=true (PHS_SILENT=1 and TERM=xterm passed inline)"
        );
        assert!(
            update_entry.helper_script.is_none(),
            "update entry must not use a helper script"
        );

        // ── cat — privileged fallback read of /usr/bin/update ─────────────────
        let cat_entry = entries
            .iter()
            .find(|e| e.command == "cat")
            .expect("cat sudo entry must be present");
        assert!(!cat_entry.explanation.is_empty());
        assert_eq!(cat_entry.args_suffix.as_deref(), Some(UPDATE_SCRIPT_PATH));
        assert!(cat_entry.helper_script.is_none());
        assert!(!cat_entry.needs_setenv);
    }

    // ── host compatibility ──────────────────────────────────────────────

    #[tokio::test]
    async fn detect_host_compatibility_returns_ok_on_non_phs_host() {
        // On a non-PHS system (dev machine, CI) the result must be Ok — never Err.
        // The exact variant (Compatible / Incompatible) depends on whether
        // /usr/bin/update is present, so we only assert that no error is returned.
        let plugin = test_plugin();
        let result = plugin.detect_host_compatibility().await;
        assert!(result.is_ok(), "detect_host_compatibility must not error");
    }

    #[tokio::test]
    async fn detect_host_compatibility_incompatible_carries_update_script_path() {
        // When incompatible the reason string must mention the expected path so
        // operators know what to look for.
        let plugin = test_plugin();
        if let Ok(HostCompatibility::Incompatible(reason)) =
            plugin.detect_host_compatibility().await
        {
            assert!(
                reason.contains(UPDATE_SCRIPT_PATH),
                "incompatible reason should mention {UPDATE_SCRIPT_PATH}: {reason}"
            );
        }
        // If Compatible, the test is vacuously true (running on a Proxmox node).
    }

    // ── discovery ───────────────────────────────────────────────────────

    #[tokio::test]
    async fn discover_software_returns_empty_without_update_script() {
        // On a non-PHS system /usr/bin/update likely does not exist.
        let plugin = test_plugin();
        let result = plugin.discover_software().await;
        assert!(result.is_ok());
        // No error; result is empty or whatever is found on the test machine.
    }

    // ── target helpers ──────────────────────────────────────────────────

    #[test]
    fn github_fetch_target_structure() {
        let target = ProxmoxHelperScriptsPlugin::github_fetch_target("BookLore", "BookLore", None);
        assert_eq!(target.plugin_type, plugin_ids::RELEASES_GITHUB.clone());
        assert_eq!(target.plugin_config_name, "GitHub Releases");
        // FetchReleases only — no agent-side roles.
        assert_eq!(target.roles.len(), 1);
        assert_eq!(target.roles[0], PluginRole::FetchReleases);
        // No owner/repo in config.
        assert!(target.plugin_config.get("owner").is_none());
        assert!(target.plugin_config.get("repo").is_none());
        // package_identifier carries the "owner/repo" override.
        assert_eq!(
            target.package_identifier.as_deref(),
            Some("BookLore/BookLore")
        );
    }

    #[test]
    fn codeberg_fetch_target_structure() {
        let target = ProxmoxHelperScriptsPlugin::codeberg_fetch_target("readeck", "readeck", None);
        assert_eq!(target.plugin_type, plugin_ids::RELEASES_FORGEJO.clone());
        assert_eq!(target.plugin_config_name, "Codeberg Releases");
        // FetchReleases only — no agent-side roles.
        assert_eq!(target.roles.len(), 1);
        assert_eq!(target.roles[0], PluginRole::FetchReleases);
        // api_base_url points to Codeberg (PHS scripts use check_for_codeberg_release).
        assert_eq!(
            target
                .plugin_config
                .get("api_base_url")
                .and_then(|v| v.as_str()),
            Some("https://codeberg.org")
        );
        // No owner/repo in config.
        assert!(target.plugin_config.get("owner").is_none());
        assert!(target.plugin_config.get("repo").is_none());
        // package_identifier carries the "owner/repo" override.
        assert_eq!(
            target.package_identifier.as_deref(),
            Some("readeck/readeck")
        );
    }

    #[test]
    fn phs_shell_target_structure() {
        let target = ProxmoxHelperScriptsPlugin::phs_shell_target(None, None);
        assert_eq!(target.plugin_type, plugin_ids::GENERIC_SHELL.clone());
        assert_eq!(target.plugin_config_name, "PHS Shell");
        assert_eq!(target.roles.len(), 2);
        assert!(target.roles.contains(&PluginRole::DetectVersion));
        assert!(target.roles.contains(&PluginRole::ExecuteUpdate));
        assert_eq!(
            target.plugin_config["version_command"],
            PHS_DETECT_VERSION_CMD
        );
        // Verify the version command uses the helper script (not raw cat).
        let version_cmd = target.plugin_config["version_command"]
            .as_str()
            .expect("version_command is a string");
        assert!(
            version_cmd.contains(PHS_VERSION_HELPER_PATH),
            "version_command must invoke the helper script, got: {version_cmd}"
        );
        assert!(
            version_cmd.starts_with("sudo "),
            "version_command must use sudo for shell-mode execution, got: {version_cmd}"
        );
        assert_eq!(target.plugin_config["update_command"], PHS_INSTALL_CMD);
        // update_command must use sudo (shell-mode, so .privileged() has no effect).
        let update_cmd = target.plugin_config["update_command"]
            .as_str()
            .expect("update_command is a string");
        assert!(
            update_cmd.starts_with("sudo "),
            "update_command must use sudo for shell-mode execution, got: {update_cmd}"
        );
        assert!(
            update_cmd.contains("PHS_SILENT=1"),
            "update_command must set PHS_SILENT=1, got: {update_cmd}"
        );
        assert!(
            update_cmd.contains("TERM=xterm"),
            "update_command must set TERM=xterm, got: {update_cmd}"
        );
        assert!(
            update_cmd.contains("/usr/bin/update"),
            "update_command must call /usr/bin/update, got: {update_cmd}"
        );
        // PHS updates must request a PTY so /dev/tty is available for prompts
        // that PHS_SILENT=1 does not suppress (e.g. low-storage warning).
        assert_eq!(
            target
                .plugin_config
                .get("prefer_interactive")
                .and_then(|v| v.as_bool()),
            Some(true),
            "phs_shell_target must set prefer_interactive=true"
        );
        // Without an override, the software item's own package_identifier
        // (the container slug) is used at runtime.
        assert!(target.package_identifier.is_none());
    }

    #[test]
    fn phs_shell_target_with_version_file_override() {
        // Paperless-ngx: version file basename "paperless" differs from slug.
        // The target must carry a package_identifier override so the Shell
        // plugin calls `uptrakit-phs-version paperless` instead of
        // `uptrakit-phs-version paperless-ngx`.
        let target = ProxmoxHelperScriptsPlugin::phs_shell_target(Some("paperless"), None);
        assert_eq!(target.plugin_type, plugin_ids::GENERIC_SHELL.clone());
        assert_eq!(
            target.plugin_config["version_command"],
            PHS_DETECT_VERSION_CMD
        );
        assert_eq!(target.plugin_config["update_command"], PHS_INSTALL_CMD);
        assert_eq!(
            target
                .plugin_config
                .get("prefer_interactive")
                .and_then(|v| v.as_bool()),
            Some(true),
            "phs_shell_target must set prefer_interactive=true"
        );
        assert_eq!(
            target.package_identifier.as_deref(),
            Some("paperless"),
            "package_identifier must be the version file basename override"
        );
    }

    #[test]
    fn github_fetch_target_series_prefix_sets_override() {
        let target = ProxmoxHelperScriptsPlugin::github_fetch_target(
            "o",
            "r",
            Some("uptrakit-controller-standalone-v"),
        );
        assert_eq!(
            target.config_override,
            Some(serde_json::json!({"tag_prefix": "uptrakit-controller-standalone-v"}))
        );
        // Shared profile stays untouched — override only.
        assert!(target.plugin_config.get("tag_prefix").is_none());
    }

    #[test]
    fn github_fetch_target_bare_v_prefix_no_override() {
        // D7 asymmetry: a prefix equal to the profile's tag_strip_prefix adds
        // no series information but would install a filter with a hard-error
        // failure mode — never synthesize it.
        let target = ProxmoxHelperScriptsPlugin::github_fetch_target("o", "r", Some("v"));
        assert!(target.config_override.is_none());
    }

    #[test]
    fn github_fetch_target_no_prefix_no_override() {
        let target = ProxmoxHelperScriptsPlugin::github_fetch_target("o", "r", None);
        assert!(target.config_override.is_none());
        let target = ProxmoxHelperScriptsPlugin::github_fetch_target("o", "r", Some(""));
        assert!(target.config_override.is_none());
    }

    #[test]
    fn codeberg_fetch_target_series_prefix_sets_override() {
        let target = ProxmoxHelperScriptsPlugin::codeberg_fetch_target("o", "r", Some("readeck-v"));
        assert_eq!(
            target.config_override,
            Some(serde_json::json!({"tag_prefix": "readeck-v"}))
        );
    }

    #[test]
    fn codeberg_fetch_target_bare_v_prefix_no_override() {
        let target = ProxmoxHelperScriptsPlugin::codeberg_fetch_target("o", "r", Some("v"));
        assert!(target.config_override.is_none());
    }

    #[test]
    fn phs_shell_target_any_prefix_sets_strip_override() {
        // Unlike tag_prefix, version_strip_prefix only normalizes — even a
        // bare "v" is synthesized.
        let target = ProxmoxHelperScriptsPlugin::phs_shell_target(None, Some("v"));
        assert_eq!(
            target.config_override,
            Some(serde_json::json!({"version_strip_prefix": "v"}))
        );
    }

    #[test]
    fn phs_shell_target_no_prefix_no_override() {
        let target = ProxmoxHelperScriptsPlugin::phs_shell_target(None, None);
        assert!(target.config_override.is_none());
        let target = ProxmoxHelperScriptsPlugin::phs_shell_target(None, Some(""));
        assert!(target.config_override.is_none());
    }

    #[test]
    fn forge_item_outputs_same_prefix_on_both_overrides() {
        let (prefix, version, targets) = ProxmoxHelperScriptsPlugin::forge_item_outputs(
            ForgeHost::GitHub,
            "o",
            "r",
            Some("app"),
            "uptrakit-controller-standalone-v0.0.7".to_string(),
        );
        assert_eq!(prefix.as_deref(), Some("uptrakit-controller-standalone-v"));
        assert_eq!(version, "0.0.7");
        assert_eq!(targets[0].plugin_type, plugin_ids::RELEASES_GITHUB.clone());
        assert_eq!(
            targets[0].config_override,
            Some(serde_json::json!({"tag_prefix": "uptrakit-controller-standalone-v"}))
        );
        assert_eq!(
            targets[1].config_override,
            Some(serde_json::json!({"version_strip_prefix": "uptrakit-controller-standalone-v"}))
        );
    }

    #[test]
    fn forge_item_outputs_bare_v_shell_override_only() {
        // D7 asymmetry through the whole seam: fetch gets no filter for a
        // plain "v", the shell target still normalizes.
        let (prefix, version, targets) = ProxmoxHelperScriptsPlugin::forge_item_outputs(
            ForgeHost::Codeberg,
            "o",
            "r",
            None,
            "v1.2.3".to_string(),
        );
        assert_eq!(prefix.as_deref(), Some("v"));
        assert_eq!(version, "1.2.3");
        assert_eq!(targets[0].plugin_type, plugin_ids::RELEASES_FORGEJO.clone());
        assert!(targets[0].config_override.is_none());
        assert_eq!(
            targets[1].config_override,
            Some(serde_json::json!({"version_strip_prefix": "v"}))
        );
    }

    #[test]
    fn forge_item_outputs_no_match_verbatim_no_overrides() {
        let (prefix, version, targets) = ProxmoxHelperScriptsPlugin::forge_item_outputs(
            ForgeHost::GitHub,
            "o",
            "r",
            None,
            "latest".to_string(),
        );
        assert!(prefix.is_none());
        assert_eq!(version, "latest");
        assert!(targets[0].config_override.is_none());
        assert!(targets[1].config_override.is_none());
    }

    #[test]
    fn apt_target_structure() {
        let target = ProxmoxHelperScriptsPlugin::apt_target();
        assert_eq!(target.plugin_type, plugin_ids::PACKAGE_MANAGER_APT.clone());
        assert_eq!(target.plugin_config_name, "APT (auto)");
        // DetectVersion + FetchReleases only — ExecuteUpdate is handled by phs_update_only_target.
        assert_eq!(target.roles.len(), 2);
        assert!(target.roles.contains(&PluginRole::DetectVersion));
        assert!(target.roles.contains(&PluginRole::FetchReleases));
        assert!(!target.roles.contains(&PluginRole::ExecuteUpdate));
        assert_eq!(target.plugin_config, serde_json::json!({}));
        assert!(target.package_identifier.is_none());
    }

    #[test]
    fn npm_target_structure() {
        let target = ProxmoxHelperScriptsPlugin::npm_target("n8n");
        assert_eq!(target.plugin_type, plugin_ids::PACKAGE_MANAGER_NPM.clone());
        assert_eq!(target.plugin_config_name, "NPM (auto)");
        // DetectVersion + FetchReleases only — ExecuteUpdate is handled by phs_update_only_target.
        assert_eq!(target.roles.len(), 2);
        assert!(target.roles.contains(&PluginRole::DetectVersion));
        assert!(target.roles.contains(&PluginRole::FetchReleases));
        assert!(!target.roles.contains(&PluginRole::ExecuteUpdate));
        assert_eq!(target.plugin_config, serde_json::json!({}));
        // The npm package name is carried as the package_identifier override.
        assert_eq!(target.package_identifier.as_deref(), Some("n8n"));
    }

    #[test]
    fn phs_update_only_target_structure() {
        let target = ProxmoxHelperScriptsPlugin::phs_update_only_target();
        assert_eq!(target.plugin_type, plugin_ids::GENERIC_SHELL.clone());
        assert_eq!(target.plugin_config_name, "PHS Shell");
        // ExecuteUpdate only — version detection and release fetching are handled
        // by the npm/APT target.
        assert_eq!(target.roles.len(), 1);
        assert_eq!(target.roles[0], PluginRole::ExecuteUpdate);
        // Config matches phs_shell_target so the controller deduplicates.
        assert_eq!(
            target.plugin_config["version_command"],
            PHS_DETECT_VERSION_CMD
        );
        assert_eq!(target.plugin_config["update_command"], PHS_INSTALL_CMD);
        // PHS updates must request a PTY so /dev/tty is available for prompts.
        assert_eq!(
            target
                .plugin_config
                .get("prefer_interactive")
                .and_then(|v| v.as_bool()),
            Some(true),
            "phs_update_only_target must set prefer_interactive=true"
        );
        // No package_identifier override — uses the software item's own identifier.
        assert!(target.package_identifier.is_none());
    }

    #[test]
    fn npm_target_scoped_package() {
        let target = ProxmoxHelperScriptsPlugin::npm_target("@angular/cli");
        assert_eq!(target.plugin_type, plugin_ids::PACKAGE_MANAGER_NPM.clone());
        assert_eq!(target.package_identifier.as_deref(), Some("@angular/cli"));
    }

    // ── end-to-end target composition ────────────────────────────────────

    #[test]
    fn uptrakit_update_line_composes_github_and_shell_targets() {
        // Spec end-to-end fixture: an /usr/bin/update line naming the uptrakit
        // source, plus that source's CT script, must compose into a GitHub
        // fetch target for worried-networking/uptrakit and a PHS shell target
        // carrying the version-file basename. Chains the real parse → analyse →
        // target builders; only the network fetch between them is stubbed (the
        // plugin's URLs are https and the suite has no TLS server).
        let update_file = r#"bash -c "$(curl -fsSL https://raw.githubusercontent.com/worried-networking/uptrakit/main/scripts/pvehs/ct/uptrakit.sh)""#;
        let scripts = parse_phs_scripts(update_file);
        assert_eq!(scripts.len(), 1);
        let script = &scripts[0];
        assert_eq!(script.slug, "uptrakit");
        assert_eq!(script.source.owner, "worried-networking");

        // Body served by the URL above at that source.
        let ct_script = r#"
APP="Uptrakit"
check_for_gh_release "uptrakit-controller-standalone" "worried-networking/uptrakit"
"#;
        let analysis = analyze_phs_script(&script.slug, ct_script);
        assert_eq!(analysis.github_owner.as_deref(), Some("worried-networking"));
        assert_eq!(analysis.github_repo.as_deref(), Some("uptrakit"));
        assert_eq!(
            analysis.version_file_basename.as_deref(),
            Some("uptrakit-controller-standalone")
        );

        let gh = ProxmoxHelperScriptsPlugin::github_fetch_target(
            analysis.github_owner.as_deref().expect("owner"),
            analysis.github_repo.as_deref().expect("repo"),
            None,
        );
        assert_eq!(gh.plugin_type, plugin_ids::RELEASES_GITHUB.clone());
        assert_eq!(
            gh.package_identifier.as_deref(),
            Some("worried-networking/uptrakit")
        );
        assert_eq!(gh.roles, vec![PluginRole::FetchReleases]);

        let shell = ProxmoxHelperScriptsPlugin::phs_shell_target(
            analysis.version_file_basename.as_deref(),
            None,
        );
        assert_eq!(shell.plugin_type, plugin_ids::GENERIC_SHELL.clone());
        assert_eq!(
            shell.package_identifier.as_deref(),
            Some("uptrakit-controller-standalone")
        );
        assert_eq!(
            shell.roles,
            vec![PluginRole::DetectVersion, PluginRole::ExecuteUpdate]
        );
    }

    // ── fetch-failure contract ───────────────────────────────────────────

    /// Minimal update script body with one CT line — enough for `parse_phs_scripts`
    /// to return one entry, triggering the CT fetch path in `discover_software`.
    const UPDATE_SCRIPT_WITH_ONE_CT: &str = r#"bash -c "$(curl -fsSL https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/sonarr.sh)""#;

    #[tokio::test]
    async fn discovery_missing_update_script_returns_empty() {
        // sentinel exit 44 = update script absent → legitimate empty (non-PHS host)
        let executor = RoutedOutputExecutor::new([("sh", "", UPDATE_SCRIPT_ABSENT_EXIT)]);
        let client = test_client_builder()
            .resolve(
                "raw.githubusercontent.com",
                "127.0.0.1:1".parse().expect("addr"),
            )
            .build()
            .expect("client");
        let plugin = test_plugin_with(executor, client);
        let result = plugin.discover_software().await.expect("ok");
        assert!(result.is_empty());
    }

    #[tokio::test]
    async fn discovery_unreadable_update_script_returns_error() {
        // non-sentinel non-zero exit = file exists but unreadable → the
        // unprivileged sh read retries with a privileged cat, which also
        // fails here, so discovery surfaces an error rather than being
        // misclassified as an empty (non-PHS) host.
        let executor = RoutedOutputExecutor::new([("sh", "", 1), ("cat", "", 1)]);
        let client = test_client_builder()
            .resolve(
                "raw.githubusercontent.com",
                "127.0.0.1:1".parse().expect("addr"),
            )
            .build()
            .expect("client");
        let plugin = test_plugin_with(executor, client);
        plugin.discover_software().await.unwrap_err();
    }

    #[tokio::test]
    async fn discovery_unreadable_update_script_falls_back_to_privileged_cat() {
        // sh exit 1 = present but unreadable; the privileged cat succeeds and
        // returns a parseable file. The CT fetch then fails (connection
        // refused), which proves the content came from the privileged read: a
        // failed read surfaces "failed to read", not a fetch error.
        let executor =
            RoutedOutputExecutor::new([("sh", "", 1), ("cat", UPDATE_SCRIPT_WITH_ONE_CT, 0)]);
        let client = test_client_builder()
            .resolve(
                "raw.githubusercontent.com",
                "127.0.0.1:1".parse().expect("addr"),
            )
            .build()
            .expect("client");
        let plugin = test_plugin_with(executor, client);
        let err = plugin.discover_software().await.unwrap_err();
        assert!(
            !err.to_string().contains("failed to read"),
            "error must come from the CT fetch, not the update-script read: {err}"
        );
    }

    #[tokio::test]
    async fn discovery_privileged_retry_uses_exact_sudoers_form() {
        // Every read fails. The recorded sequence must be: the unprivileged
        // sh sentinel read, then exactly `cat /usr/bin/update` with the
        // privileged flag — token-for-token the sudoers grant.
        let executor = RecordingExecutor::failed(1);
        let plugin = test_plugin_with(executor.clone(), test_http_client());
        plugin.discover_software().await.unwrap_err();
        let recorded = executor.recorded();
        assert_eq!(recorded.len(), 2, "unprivileged read then privileged retry");
        assert!(!recorded[0].privileged);
        assert!(recorded[1].privileged);
        assert_eq!(
            recorded[1].timeout, None,
            "the backstopped cat read must not set a per-call timeout"
        );
        let CommandMode::Exec { program, args } = &recorded[1].mode else {
            panic!("privileged retry must use exec mode, not a shell wrapper");
        };
        assert_eq!(program, "cat");
        assert_eq!(args, &vec![UPDATE_SCRIPT_PATH.to_string()]);
    }

    #[tokio::test]
    async fn discovery_keeps_an_unkillable_privileged_read_typed() {
        let calls = std::sync::atomic::AtomicU32::new(0);
        let executor = RecordingExecutor::erroring(move || {
            let first = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            Err(report!(if first {
                uptrakit_command::CommandError::CommandFailed(1)
            } else {
                uptrakit_command::CommandError::TimedOutUnkillable
            }))
        });
        let plugin = test_plugin_with(executor.clone(), test_http_client());
        let err = plugin.discover_software().await.unwrap_err();
        assert_eq!(executor.recorded().len(), 2);
        assert!(
            matches!(err.current_context(), PluginError::TimedOutUnkillable),
            "{err}"
        );
    }

    /// A version command that did not finish says nothing about the software, so
    /// it must not read as "not installed".
    #[tokio::test]
    async fn version_commands_report_an_unfinished_command_as_an_error() {
        let executor = RecordingExecutor::erroring(|| {
            Err(report!(uptrakit_command::CommandError::TimedOutUnkillable))
        });
        let plugin = test_plugin_with(executor, test_http_client());
        for result in [
            plugin.phs_version("sonarr").await,
            plugin.dpkg_version("sonarr").await,
            plugin.npm_global_version("sonarr").await,
        ] {
            let err = result.expect_err("an unfinished command must fail");
            assert!(
                matches!(err.current_context(), PluginError::TimedOutUnkillable),
                "{err}"
            );
        }
    }

    /// `dpkg-query` and `npm list` exit 1 for a package that is not installed.
    /// A remote shell exits 127 for a missing program.
    #[tokio::test]
    async fn version_commands_report_exit_1_and_127_as_not_installed() {
        for exit_code in [1, 127] {
            let plugin = test_plugin_with(RecordingExecutor::failed(exit_code), test_http_client());
            for result in [
                plugin.phs_version("sonarr").await,
                plugin.dpkg_version("sonarr").await,
                plugin.npm_global_version("sonarr").await,
            ] {
                assert_eq!(result.expect("the software is absent"), None);
            }
        }
    }

    /// The version helper as `sudo -n` runs it on a host: exit 1 with `stderr`.
    /// `installed` answers the check for the helper file.
    struct FailingHelper {
        stderr: &'static str,
        installed: bool,
    }

    #[async_trait]
    impl CommandExecutor for FailingHelper {
        async fn execute(
            &self,
            _spec: &CommandSpec,
            output_tx: &tokio::sync::mpsc::Sender<uptrakit_command::UpdateOutputLine>,
        ) -> uptrakit_command::Result<uptrakit_command::CommandOutput> {
            for line in self.stderr.lines() {
                uptrakit_command::send_output(
                    output_tx,
                    line,
                    uptrakit_shared_types::OutputStreamType::Stderr,
                )
                .await;
            }
            bail!(uptrakit_command::CommandError::CommandFailed(1))
        }

        async fn execute_quiet(
            &self,
            spec: &CommandSpec,
        ) -> uptrakit_command::Result<uptrakit_command::CommandOutput> {
            if !spec.privileged && self.installed {
                return Ok(uptrakit_command::CommandOutput {
                    output: String::new(),
                    exit_code: 0,
                });
            }
            bail!(uptrakit_command::CommandError::CommandFailed(1))
        }
    }

    /// sudo exits 1 when it refuses a command, and the helper exits 1 when it
    /// finds no version. The messages come from sudo 1.9.13p3, sudo-rs,
    /// coreutils, uutils and BusyBox.
    #[tokio::test]
    async fn phs_version_tells_a_refused_sudo_from_an_absent_version() {
        let version = |stderr, installed| async move {
            let executor = Arc::new(FailingHelper { stderr, installed });
            test_plugin_with(executor, test_http_client())
                .phs_version("sonarr")
                .await
        };
        for refused in [
            "sudo: a password is required",
            "Sorry, user bob is not allowed to execute '/usr/local/bin/uptrakit-phs-version sonarr' as root on ct.",
            "sudo-rs: interactive authentication is required",
            "sudo-rs: I'm sorry bob. I'm afraid I can't do that",
            "sudo: unable to resolve host ct: Name or service not known\nsudo: a password is required",
            // The agent runs the helper without sudo and cannot read /root.
            "cat: /root/.sonarr: Permission denied",
            "cat: /root/.sonarr: Permission denied (os error 13)",
            "",
        ] {
            let error = version(refused, true)
                .await
                .expect_err("a refused call says nothing about the software");
            assert!(
                error
                    .to_string()
                    .contains(refused.lines().last().unwrap_or("")),
                "{refused}: {error}"
            );
            assert_eq!(
                version(refused, false)
                    .await
                    .expect("no helper is installed"),
                None,
                "{refused}"
            );
        }
        for absent in [
            "cat: /root/.sonarr: No such file or directory",
            "cat: /root/.sonarr: No such file or directory (os error 2)",
            "cat: can't open '/root/.sonarr': No such file or directory",
            "cat: /root/.sonarr: Datei oder Verzeichnis nicht gefunden",
            "sudo: unable to resolve host ct: Name or service not known\ncat: /root/.sonarr: No such file or directory",
            "uptrakit-phs-version: invalid PHS slug (forbidden characters): a_b",
            "uptrakit-phs-version: no version file: /root/.sonarr",
        ] {
            assert_eq!(
                version(absent, true).await.expect("the helper ran"),
                None,
                "{absent}"
            );
        }
    }

    /// The helper script itself, with `/root` moved to a temporary directory and
    /// `id -u` answered by a stub. Exit 1 is only for an absent version.
    #[test]
    fn phs_version_helper_exits_1_only_without_a_version_file() {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().display().to_string();
        let script = PHS_VERSION_HELPER_CONTENT.replace("/root/", &format!("{dir}/"));
        std::fs::write(root.path().join(".sonarr"), "4.0.1\n").expect("version file");
        // A read of a directory fails for every user, also for root.
        std::fs::create_dir(root.path().join(".broken")).expect("unreadable entry");
        let run = |uid: &str, slug: &str| {
            let output = std::process::Command::new("sh")
                .args([
                    "-c",
                    &format!("id() {{ echo {uid}; }}\n{script}"),
                    "sh",
                    slug,
                ])
                .output()
                .expect("sh runs");
            (
                output.status.code(),
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )
        };
        assert_eq!(
            run("0", "sonarr"),
            (Some(0), "4.0.1\n".to_string(), String::new())
        );
        assert_eq!(
            run("0", "radarr"),
            (
                Some(1),
                String::new(),
                format!("uptrakit-phs-version: no version file: {dir}/.radarr\n")
            )
        );
        assert_eq!(run("0", "broken").0, Some(3));
        for slug in ["sonarr", "radarr"] {
            assert_eq!(
                run("1000", slug),
                (
                    Some(3),
                    String::new(),
                    "uptrakit-phs-version: must run as root\n".to_string()
                )
            );
        }
    }

    /// Any other exit code means that the command failed, for example exit 2 of
    /// `dpkg-query` for a database it cannot read.
    #[tokio::test]
    async fn version_commands_report_another_exit_code_as_an_error() {
        let plugin = test_plugin_with(RecordingExecutor::failed(2), test_http_client());
        for result in [
            plugin.phs_version("sonarr").await,
            plugin.dpkg_version("sonarr").await,
            plugin.npm_global_version("sonarr").await,
        ] {
            result.expect_err("a failed command must fail");
        }
    }

    #[tokio::test]
    async fn npm_global_version_reports_unparseable_json_as_an_error() {
        let executor = uptrakit_plugin_infrastructure_core::testing::FixedOutputExecutor::success(
            "npm warn {",
        );
        test_plugin_with(executor, test_http_client())
            .npm_global_version("sonarr")
            .await
            .expect_err("unparseable output must fail");
    }

    /// The default deadline of the executor bounds the call. The sudoers entry
    /// has no root `TIMEOUT=` backstop.
    #[tokio::test]
    async fn phs_version_helper_call_sets_no_per_call_timeout() {
        let executor = RecordingExecutor::ok(0);
        let plugin = test_plugin_with(executor.clone(), test_http_client());
        plugin.phs_version("sonarr").await.expect("exit 0");
        let recorded = executor.recorded();
        assert_eq!(recorded.len(), 1);
        assert!(recorded[0].privileged);
        assert_eq!(recorded[0].timeout, None);
    }

    #[tokio::test]
    async fn discovery_readable_update_script_never_calls_sudo() {
        // Readable empty file (exit 0): exactly one executor call, no retry.
        let executor = RecordingExecutor::ok(0);
        let plugin = test_plugin_with(executor.clone(), test_http_client());
        let result = plugin.discover_software().await.expect("empty discovery");
        assert!(result.is_empty());
        assert_eq!(
            executor.recorded().len(),
            1,
            "no privileged retry on a readable file"
        );
    }

    #[tokio::test]
    async fn discovery_err_shaped_absent_sentinel_returns_empty_without_retry() {
        // SSH-executor shape: Err(CommandFailed(44)) instead of Ok(exit 44).
        let executor = RecordingExecutor::failed(UPDATE_SCRIPT_ABSENT_EXIT);
        let plugin = test_plugin_with(executor.clone(), test_http_client());
        let result = plugin.discover_software().await.expect("empty discovery");
        assert!(result.is_empty());
        assert_eq!(
            executor.recorded().len(),
            1,
            "the absent sentinel must not trigger the privileged retry"
        );
    }

    #[tokio::test]
    async fn discovery_ct_script_fetch_failure_returns_error() {
        // sh exit 0 with CT content → parse_phs_scripts finds 1 script →
        // fetch_text("raw.githubusercontent.com/...sonarr.sh") → connect refused → FetchOutcome::Err →
        // must now return Err (not Ok with partial snapshot)
        let executor = RoutedOutputExecutor::new([("sh", UPDATE_SCRIPT_WITH_ONE_CT, 0)]);
        let client = test_client_builder()
            .resolve(
                "raw.githubusercontent.com",
                "127.0.0.1:1".parse().expect("addr"),
            )
            .build()
            .expect("client");
        let plugin = test_plugin_with(executor, client);
        plugin.discover_software().await.unwrap_err();
    }

    // ── fetch_text status mapping ────────────────────────────────────────

    /// Spawn a minimal HTTP responder returning `status_line` with an empty
    /// body for every request; returns its bound address. Plain HTTP only —
    /// the plugin's real URLs are https, so these tests exercise `fetch_text`
    /// directly rather than the full discovery flow.
    async fn spawn_static_responder(status_line: &'static str) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    // `let _ =` is denied (clippy::let_underscore_must_use);
                    // expect() is fine here (allow-expect-in-tests) and a
                    // panic in this detached task cannot fail the test. The
                    // read amount must be handled (clippy::unused_io_amount).
                    let mut buf = [0u8; 1024];
                    let n = socket.read(&mut buf).await.expect("read request");
                    if n == 0 {
                        return; // client closed without sending a request
                    }
                    let response = format!(
                        "HTTP/1.1 {status_line}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    socket
                        .write_all(response.as_bytes())
                        .await
                        .expect("write response");
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn fetch_text_maps_404_to_not_found() {
        let addr = spawn_static_responder("404 Not Found").await;
        let executor = RoutedOutputExecutor::new([("sh", "", 0)]);
        let plugin = test_plugin_with(executor, test_http_client());
        let outcome = plugin.fetch_text(&format!("http://{addr}/gone.sh")).await;
        assert!(matches!(outcome, FetchOutcome::NotFound));
    }

    #[tokio::test]
    async fn fetch_text_maps_500_to_err() {
        let addr = spawn_static_responder("500 Internal Server Error").await;
        let executor = RoutedOutputExecutor::new([("sh", "", 0)]);
        let plugin = test_plugin_with(executor, test_http_client());
        let outcome = plugin.fetch_text(&format!("http://{addr}/x.sh")).await;
        assert!(matches!(outcome, FetchOutcome::Err(_)));
    }

    #[tokio::test]
    async fn fetch_text_maps_200_to_ok() {
        let addr = spawn_static_responder("200 OK").await;
        let executor = RoutedOutputExecutor::new([("sh", "", 0)]);
        let plugin = test_plugin_with(executor, test_http_client());
        let outcome = plugin.fetch_text(&format!("http://{addr}/x.sh")).await;
        assert!(matches!(outcome, FetchOutcome::Ok(body) if body.is_empty()));
    }

    #[tokio::test]
    async fn fetch_text_maps_connect_refused_to_err() {
        let executor = RoutedOutputExecutor::new([("sh", "", 0)]);
        let plugin = test_plugin_with(executor, test_http_client());
        let outcome = plugin.fetch_text("http://127.0.0.1:1/x.sh").await;
        assert!(matches!(outcome, FetchOutcome::Err(_)));
    }

    /// Spawn a minimal HTTP responder that replies `200 OK` with `body` as
    /// its exact response body for every request; returns its bound address.
    /// Unlike `spawn_static_responder` (which always answers with an empty
    /// body), this proves `fetch_text` passes the response body through
    /// unchanged rather than discarding it.
    async fn spawn_body_responder(body: impl Into<String>) -> std::net::SocketAddr {
        let body = body.into();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let body = body.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    // `let _ =` is denied (clippy::let_underscore_must_use);
                    // expect() is fine here (allow-expect-in-tests) and a
                    // panic in this detached task cannot fail the test. The
                    // read amount must be handled (clippy::unused_io_amount).
                    let mut buf = [0u8; 1024];
                    let n = socket.read(&mut buf).await.expect("read request");
                    if n == 0 {
                        return; // client closed without sending a request
                    }
                    let content_length = body.len();
                    let mut response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {content_length}\r\nconnection: close\r\n\r\n"
                    )
                    .into_bytes();
                    response.extend_from_slice(body.as_bytes());
                    socket.write_all(&response).await.expect("write response");
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn fetch_text_returns_response_body() {
        let body = "#!/usr/bin/env bash\nAPP=\"demo\"\n";
        let addr = spawn_body_responder(body).await;
        let executor = RoutedOutputExecutor::new([("sh", "", 0)]);
        let plugin = test_plugin_with(executor, test_http_client());
        let outcome = plugin.fetch_text(&format!("http://{addr}/x.sh")).await;
        assert!(matches!(outcome, FetchOutcome::Ok(actual) if actual == body));
    }

    // ── fetch_text cap enforcement ───────────────────────────────────────

    #[tokio::test]
    async fn fetch_text_rejects_over_cap_body() {
        let body = "x".repeat(MAX_FETCH_TEXT_BYTES + 1);
        let addr = spawn_body_responder(body).await;
        let executor = RoutedOutputExecutor::new([("sh", "", 0)]);
        let plugin = test_plugin_with(executor, test_http_client());
        let outcome = plugin.fetch_text(&format!("http://{addr}/x.sh")).await;
        let FetchOutcome::Err(FetchError::Body(e)) = outcome else {
            panic!("expected FetchOutcome::Err(FetchError::Body(_)), got a different outcome");
        };
        assert!(matches!(
            e.current_context(),
            BodyReadError::TooLarge { .. }
        ));
    }

    #[tokio::test]
    async fn fetch_text_returns_small_body() {
        let body = "x".repeat(1024);
        let addr = spawn_body_responder(body.clone()).await;
        let executor = RoutedOutputExecutor::new([("sh", "", 0)]);
        let plugin = test_plugin_with(executor, test_http_client());
        let outcome = plugin.fetch_text(&format!("http://{addr}/x.sh")).await;
        assert!(matches!(outcome, FetchOutcome::Ok(actual) if actual == body));
    }
}
