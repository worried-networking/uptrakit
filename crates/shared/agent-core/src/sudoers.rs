//! Sudoers management helpers shared by every writer of the drop-in file.
//!
//! This module handles sudo detection, sudoers file generation, and writing the
//! sudoers drop-in file through a [`RemoteExecutor`], so it serves both writers:
//! the SSH host sync flow (`uptrakit-agent-ssh` bootstrap and `sync`) over an SSH
//! executor, and the local `bootstrap-host` subcommand over a local executor. See
//! `docs/security/sudoers-management.md`.

use rootcause::prelude::*;
use uptrakit_command::{RemoteExecutor, shell_escape};
use uptrakit_plugin_infrastructure_registry::{SudoCommandEntry, SudoHelperScript};
use uptrakit_shared_macros::impl_report_conversion;

use crate::sudo_grants::{self, DeclaredCommand, GrantDecision};

/// Errors from host sudoers/helper provisioning.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SudoersError {
    /// A provisioning command failed on the host.
    #[error("sudoers provisioning command failed: {0}")]
    Command(String),
}

/// Result alias covering every function in this module.
pub type Result<T> = std::result::Result<T, rootcause::Report<SudoersError>>;

impl_report_conversion!(uptrakit_command::CommandError => SudoersError, |e| SudoersError::Command(e.to_string()));

// ── Detection ──────────────────────────────────────────────────────────

/// Detect whether the current SSH user is root by running `id -u`.
///
/// Returns `false` on any error so callers can proceed conservatively.
pub async fn detect_is_root(executor: &dyn RemoteExecutor) -> Result<bool> {
    let result = executor
        .exec_command("id -u")
        .await
        .context_to::<SudoersError>()?;
    Ok(result.exit_code == 0 && result.stdout.trim() == "0")
}

/// Detect whether the current SSH user has at least one passwordless sudo
/// entry via `sudo -n -l`.
///
/// Returns `false` on any error or non-zero exit. Only meaningful when
/// [`detect_is_root`] returned `false`.
pub async fn detect_sudo_available(executor: &dyn RemoteExecutor) -> Result<bool> {
    let result = executor
        .exec_command("sudo -n -l")
        .await
        .context_to::<SudoersError>()?;
    Ok(result.exit_code == 0)
}

// ── Sudoers content ────────────────────────────────────────────────────

/// A command entry with its resolved absolute path on the remote host.
#[non_exhaustive]
pub struct ResolvedSudoCommand {
    /// Absolute path of the command on the remote host (e.g. `/usr/bin/apt-get`).
    pub command_path: String,
    /// Human-readable explanation, shown as a sudoers comment.
    pub explanation: String,
    /// When `true`, the sudoers entry includes `SETENV:` so the agent can pass
    /// inline `NAME=VALUE` env var assignments before the program name.
    /// Propagated from [`SudoCommandEntry::needs_setenv`].
    pub needs_setenv: bool,
    /// Sudoers `TIMEOUT=` backstop copied from the declaring `SudoCommandEntry`;
    /// rendered only when the target's sudo supports it.
    pub root_backstop: Option<std::time::Duration>,
}

impl ResolvedSudoCommand {
    /// A resolved entry: absolute `command_path` (with any `args_suffix`),
    /// the sudoers comment `explanation`, the `SETENV:` flag and the
    /// optional `TIMEOUT=` backstop.
    pub fn new(
        command_path: String,
        explanation: String,
        needs_setenv: bool,
        root_backstop: Option<std::time::Duration>,
    ) -> Self {
        Self {
            command_path,
            explanation,
            needs_setenv,
            root_backstop,
        }
    }

    /// The resolved form of a declared `entry` at `command_path`: the
    /// explanation, `SETENV:` flag and `TIMEOUT=` backstop all come from the
    /// declaration.
    pub fn from_entry(command_path: String, entry: &SudoCommandEntry) -> Self {
        Self::new(
            command_path,
            entry.explanation.clone(),
            entry.needs_setenv,
            entry.root_backstop,
        )
    }

    /// The grant for a helper-script `entry`: it names the helper's install
    /// path, never the bare command, and needs no `command -v` resolution.
    pub fn for_helper(helper: &SudoHelperScript, entry: &SudoCommandEntry) -> Self {
        Self::from_entry(helper.install_path.to_string(), entry)
    }

    /// The grant for a plain `entry` whose `command -v` resolved to
    /// `resolved_path`: the absolute path (not the bare command) followed by
    /// the entry's `args_suffix`, when it declares one.
    pub fn for_resolved_path(resolved_path: String, entry: &SudoCommandEntry) -> Self {
        let command_path = match &entry.args_suffix {
            Some(suffix) => format!("{resolved_path} {suffix}"),
            None => resolved_path,
        };
        Self::from_entry(command_path, entry)
    }
}

/// Describes what to write to the sudoers file.
pub enum SudoersContent {
    /// Write `NOPASSWD: ALL` — maximum permissions, legacy fallback.
    AllCommands,
    /// Write one entry per resolved command — minimal, specific permissions.
    SpecificCommands(Vec<ResolvedSudoCommand>),
}

/// Install a helper script on the remote host at `helper.install_path`.
///
/// The script is written with mode `0755`. If a file already exists at the
/// path it is overwritten — the content is deterministic so idempotency is
/// preserved.
///
/// `privileged` controls whether write commands are prefixed with `sudo`:
/// - `true` when the auth user is non-root and has passwordless sudo.
/// - `false` when the auth user is root.
pub async fn install_helper_script(
    executor: &dyn RemoteExecutor,
    helper: &SudoHelperScript,
    privileged: bool,
) -> Result<()> {
    let sudo_prefix = if privileged { "sudo " } else { "" };
    let escaped_path = shell_escape(helper.install_path);
    let escaped_content = shell_escape(helper.content);

    // Write the script and make it executable.  `printf '%s'` avoids the
    // backslash interpretation that some `echo` implementations apply.
    let cmd = format!(
        "printf '%s' {escaped_content} | {sudo_prefix}tee {escaped_path} > /dev/null && \
         {sudo_prefix}chmod 755 {escaped_path}"
    );
    let result = executor
        .exec_command(&cmd)
        .await
        .context_to::<SudoersError>()?;
    if result.exit_code != 0 {
        bail!(SudoersError::Command(format!(
            "failed to install helper script '{}': {}",
            helper.install_path,
            result.stderr.trim()
        )));
    }

    tracing::debug!(path = helper.install_path, "installed sudo helper script");
    Ok(())
}

/// Resolve a command name to its absolute path on the remote host via
/// `command -v <name>`.
///
/// Returns `None` if the command is not found or the session fails.
pub async fn resolve_command_path(
    executor: &dyn RemoteExecutor,
    command: &str,
) -> Result<Option<String>> {
    let escaped = shell_escape(command);
    let cmd = format!("command -v {escaped}");
    let result = executor
        .exec_command(&cmd)
        .await
        .context_to::<SudoersError>()?;
    if result.exit_code != 0 {
        return Ok(None);
    }
    let path = result.stdout.trim().to_string();
    if path.is_empty() {
        Ok(None)
    } else {
        Ok(Some(path))
    }
}

/// Generate the text content of a sudoers drop-in file for `username`.
///
/// # Format
///
/// For `AllCommands`:
/// ```text
/// # Managed by Uptrakit - DO NOT EDIT MANUALLY
/// # Regenerated by uptrakit: SSH host sync or 'bootstrap-host'
/// alice ALL=(root) NOPASSWD: ALL
/// ```
///
/// For `SpecificCommands`:
/// ```text
/// # Managed by Uptrakit - DO NOT EDIT MANUALLY
/// # Regenerated by uptrakit: SSH host sync or 'bootstrap-host'
/// # /usr/bin/apt-get: Install or upgrade APT packages
/// alice ALL=(root) NOPASSWD: SETENV: /usr/bin/apt-get
/// ```
///
/// ## `SETENV:` tag
///
/// The `SETENV:` tag is included on a per-entry basis, controlled by
/// [`ResolvedSudoCommand::needs_setenv`] (propagated from
/// [`SudoCommandEntry::needs_setenv`]). It allows the agent to pass env vars
/// as inline `NAME=VALUE` assignments before the program name when calling
/// `sudo` (e.g. `sudo DEBIAN_FRONTEND=noninteractive apt-get update`).
/// Without it, sudo rejects those assignments.
///
/// `SETENV:` does **not** override `env_reset` — sudo's built-in `env_delete`
/// list still strips dangerous vars like `LD_PRELOAD` before they reach the
/// privileged process. Only set `needs_setenv` when the plugin invokes that
/// command with [`CommandSpec::with_env`] combined with `.privileged()`.
///
/// ## Command argument escaping
///
/// Plugin declarations and infrastructure sync results provide command specs in
/// normal command-token form (for example `apt-get -o KEY=value upgrade *`).
/// Before writing sudoers lines, this module escapes the subset of characters
/// that `sudoers(5)` treats specially inside command arguments: `,`, `:`, `=`,
/// `\`, and a leading `^`. Wildcard characters remain unescaped so existing
/// sudoers matching semantics are preserved, including wildcard tokens that
/// appear in the middle of the argument list.
fn escape_sudoers_arg_token(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    for (idx, ch) in token.chars().enumerate() {
        let needs_escape = matches!(ch, ',' | ':' | '=' | '\\') || (idx == 0 && ch == '^');
        if needs_escape {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn render_sudoers_command_spec(command_spec: &str) -> String {
    command_spec
        .split_whitespace()
        .map(escape_sudoers_arg_token)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Render the sudoers drop-in text for `username`.
///
/// `timeout_supported` states whether the target's sudo understands the
/// `TIMEOUT=` command option; when `false`, no `TIMEOUT=` is emitted and the
/// output equals the pre-backstop file byte for byte.
pub fn generate_sudoers_content(
    username: &str,
    content: &SudoersContent,
    timeout_supported: bool,
) -> String {
    let mut out = String::new();
    out.push_str("# Managed by Uptrakit - DO NOT EDIT MANUALLY\n");
    out.push_str("# Regenerated by uptrakit: SSH host sync or 'bootstrap-host'\n");

    match content {
        SudoersContent::AllCommands => {
            out.push_str(&format!("{username} ALL=(root) NOPASSWD: ALL\n"));
        }
        SudoersContent::SpecificCommands(entries) => {
            for entry in entries {
                out.push_str(&format!(
                    "# {}: {}\n",
                    entry.command_path, entry.explanation
                ));
                let setenv = if entry.needs_setenv { "SETENV: " } else { "" };
                let timeout = match entry.root_backstop.filter(|_| timeout_supported) {
                    Some(t) => format!("TIMEOUT={} ", t.as_secs()),
                    None => String::new(),
                };
                let rendered_command = render_sudoers_command_spec(&entry.command_path);
                // sudoers(5) Cmnd_Spec grammar: command options (TIMEOUT=)
                // come before the Tag_Spec list (NOPASSWD:, SETENV:).
                // visudo -cf in write_sudoers_file is the second defence.
                out.push_str(&format!(
                    "{username} ALL=(root) {timeout}NOPASSWD: {setenv}{rendered_command}\n"
                ));
            }
        }
    }

    out
}

/// Ensure the managed user is a member of the `docker` group when Docker is present.
///
/// Steps:
/// 1. Run `getent group docker` (read-only, no sudo required) to detect Docker.
/// 2. If the group is absent, log a debug message and return `Ok(())` — non-fatal.
/// 3. Run `[sudo] usermod -aG docker <username>`.
/// 4. If `usermod` fails, emit a `tracing::warn!` with the stderr and return
///    `Ok(())` — also non-fatal (the host may already be a member, or the
///    command may be missing).
///
/// `privileged` mirrors the same flag used by [`write_sudoers_file`]:
/// `true` when the auth user is non-root and has passwordless sudo, `false`
/// when the auth user is root.
pub async fn ensure_docker_group_membership(
    executor: &dyn RemoteExecutor,
    username: &str,
    privileged: bool,
) -> Result<()> {
    let check = executor
        .exec_command("getent group docker")
        .await
        .context_to::<SudoersError>()?;
    if check.exit_code != 0 {
        tracing::debug!("docker group not found, skipping group membership configuration");
        return Ok(());
    }

    let sudo_prefix = if privileged { "sudo " } else { "" };
    let escaped_username = shell_escape(username);
    let cmd = format!("{sudo_prefix}usermod -aG docker {escaped_username}");
    let result = executor
        .exec_command(&cmd)
        .await
        .context_to::<SudoersError>()?;
    if result.exit_code != 0 {
        tracing::warn!(
            stderr = result.stderr.trim(),
            user = username,
            "failed to add user to docker group (non-fatal)"
        );
        return Ok(());
    }

    tracing::info!(user = username, "added user to docker group");
    Ok(())
}

/// Whether a `sudo -V` first line names a sudo that supports `TIMEOUT=`:
/// it must be Todd Miller's sudo (`Sudo version X`) at >= 1.8.20. Other
/// implementations (for example sudo-rs, `sudo-rs 0.2.8`, whose visudo
/// rejects `TIMEOUT`) never qualify, whatever their version number.
fn sudo_timeout_supported(first_line: &str) -> bool {
    first_line
        .strip_prefix("Sudo version ")
        .and_then(|version| version.parse::<uptrakit_shared_types::SudoVersion>().ok())
        .is_some_and(|v| v >= uptrakit_shared_types::SUDO_TIMEOUT_MIN)
}

/// The sudo version probe. sudo translates its version line (a German sudo
/// prints `Sudo-Version X`), so the probe pins the C locale. `env` sets it in
/// every login shell, also one without `NAME=VALUE command` syntax.
const SUDO_VERSION_COMMAND: &str = "env LC_ALL=C sudo -V";

/// Probe the target's sudo for `TIMEOUT=` support via `sudo -V`. Any
/// failure — no sudo, non-zero exit, another sudo implementation, an
/// unparseable first line — disables the backstop: the generated file must
/// stay valid on every sudo.
pub async fn probe_sudo_timeout_support(executor: &dyn RemoteExecutor) -> bool {
    let Ok(result) = executor.exec_command(SUDO_VERSION_COMMAND).await else {
        return false;
    };
    if result.exit_code != 0 {
        return false;
    }
    result
        .stdout
        .lines()
        .next()
        .is_some_and(sudo_timeout_supported)
}

/// Drift between declared sudo entries and the live `sudo -n -l` grants.
#[non_exhaustive]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SudoersDelta {
    /// Rendered command specs that sudo does not permit as declared.
    pub missing_commands: Vec<String>,
    /// Rendered command specs whose grant lacks the declared `TIMEOUT=`.
    pub missing_timeouts: Vec<String>,
}

impl SudoersDelta {
    /// `true` when the grants match the declared entries.
    pub fn is_empty(&self) -> bool {
        self.missing_commands.is_empty() && self.missing_timeouts.is_empty()
    }
}

/// Compare `sudo -n -l` output (`grants`) with the declared `entries`.
///
/// Drift means that sudo does not run a declared command as `bootstrap-host`
/// would permit it. The check reads the grants as sudo does: the last matching
/// grant wins, a grant without arguments covers all arguments, wildcards
/// match as in sudoers(5), and a command of a list inherits the tags of the
/// command before it. A grant counts as missing in these cases:
///
/// - It does not cover all declared arguments, or a later grant or denial
///   takes a part of them away.
/// - It has no `NOPASSWD:`, because the agent runs `sudo -n`.
/// - It has no `SETENV:` and the entry declares it. A blanket `ALL` grant
///   implies the tag.
/// - Its runas part is not `(root)`, `(ALL)` or `(ALL : ALL)`, because the agent
///   runs its commands as root.
///
/// A hand-written sudoers can still permit a command in a form that this check
/// reports as drift: another path to the same binary (`/bin/apt-get` on a
/// merged-/usr host), several grants that cover the arguments only together,
/// a regular expression or a digest. The check does not see a denial of
/// another path to the same binary.
///
/// Each entry resolves exactly as `bootstrap-host` resolves it: a helper
/// script's install path, or `command -v <command>` plus `args_suffix`. An
/// entry whose command does not resolve is skipped, as bootstrap skips it. The
/// timeout is checked only when the local sudo supports it, so an old-sudo host
/// does not report drift for a backstop the generator would not write either.
///
/// # Errors
/// A `command -v` resolution that fails to execute through `resolver`
/// (a resolution that runs and finds nothing skips the entry instead).
pub async fn verify_sudoers(
    resolver: &dyn RemoteExecutor,
    grants: &str,
    entries: &[SudoCommandEntry],
) -> Result<SudoersDelta> {
    let timeout_supported = probe_sudo_timeout_support(resolver).await;
    let mut delta = SudoersDelta::default();
    for entry in entries {
        let resolved = match &entry.helper_script {
            Some(helper) => ResolvedSudoCommand::for_helper(helper, entry),
            None => {
                let Some(path) = resolve_command_path(resolver, &entry.command).await? else {
                    continue;
                };
                ResolvedSudoCommand::for_resolved_path(path, entry)
            }
        };
        let rendered = render_sudoers_command_spec(&resolved.command_path);
        let declared = DeclaredCommand {
            spec: &rendered,
            needs_setenv: entry.needs_setenv,
            timeout: entry.root_backstop.filter(|_| timeout_supported),
        };
        match sudo_grants::decide(grants, declared) {
            GrantDecision::Granted => {}
            GrantDecision::WithoutTimeout => delta.missing_timeouts.push(rendered),
            GrantDecision::Refused => delta.missing_commands.push(rendered),
        }
    }
    Ok(delta)
}

/// Write the sudoers drop-in for `username`, validating before activation:
/// content goes to `<file>.tmp.<pid>`, is `chmod 0440`ed and checked with
/// `visudo -cf`, and only then moved into place. On any failure the temp file
/// is removed and an existing drop-in stays untouched. Idempotent.
///
/// `privileged` controls whether write commands are prefixed with `sudo`:
/// - `true` when the auth user is non-root and has passwordless sudo.
/// - `false` when the auth user is root.
pub async fn write_sudoers_file(
    executor: &dyn RemoteExecutor,
    username: &str,
    content: &SudoersContent,
    privileged: bool,
) -> Result<()> {
    let timeout_supported = probe_sudo_timeout_support(executor).await;
    let sudoers_content = generate_sudoers_content(username, content, timeout_supported);
    let sudoers_file = format!("/etc/sudoers.d/uptrakit-{username}");
    // The `.` in the temp name is load-bearing: sudo's `#includedir` skips
    // filenames containing a dot, so an unvalidated temp file is inert even
    // while it sits in /etc/sudoers.d/. The pid suffix keeps concurrent
    // writers (SSH sync vs bootstrap-host) from clobbering each other's temp.
    let tmp_file = format!("{sudoers_file}.tmp.{}", std::process::id());
    let sudo_prefix = if privileged { "sudo " } else { "" };

    // `visudo` commonly lives in /usr/sbin, outside non-root PATHs.
    let visudo = resolve_command_path(executor, "visudo")
        .await?
        .unwrap_or_else(|| "/usr/sbin/visudo".to_string());

    let command = format!(
        "printf '%s' {} | {sudo_prefix}tee {} > /dev/null && {sudo_prefix}chmod 440 {} && {sudo_prefix}{} -cf {} && {sudo_prefix}mv {} {} || {{ {sudo_prefix}rm -f {}; echo 'uptrakit sudoers install failed (write/validate/activate pipeline)' >&2; exit 1; }}",
        shell_escape(&sudoers_content),
        shell_escape(&tmp_file),
        shell_escape(&tmp_file),
        shell_escape(&visudo),
        shell_escape(&tmp_file),
        shell_escape(&tmp_file),
        shell_escape(&sudoers_file),
        shell_escape(&tmp_file),
    );
    let result = executor
        .exec_command(&command)
        .await
        .context_to::<SudoersError>()?;
    if result.exit_code != 0 {
        bail!(SudoersError::Command(format!(
            "failed to install sudoers file '{sudoers_file}': {}",
            result.stderr.trim()
        )));
    }
    tracing::debug!(file = %sudoers_file, "sudoers file installed and validated");
    Ok(())
}

// ── Tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "test code: `assert!(r.is_ok())` is idiomatic in tests where the success value is not inspected"
    )]

    use super::*;
    use uptrakit_plugin_infrastructure_core::SUDO_REFRESH_BACKSTOP;

    // ── generate_sudoers_content ─────────────────────────────────────────

    #[test]
    fn generate_sudoers_all_commands() {
        let content = SudoersContent::AllCommands;
        let text = generate_sudoers_content("alice", &content, false);

        assert!(text.contains("# Managed by Uptrakit"));
        assert!(text.contains("Regenerated by uptrakit: SSH host sync or 'bootstrap-host'"));
        assert!(text.contains("alice ALL=(root) NOPASSWD: ALL"));
        assert!(!text.contains("/usr/bin/"));
    }

    #[test]
    fn generate_sudoers_specific_commands_with_setenv() {
        let content = SudoersContent::SpecificCommands(vec![ResolvedSudoCommand {
            command_path: "/usr/bin/apt-get".to_string(),
            explanation: "Install or upgrade an APT package".to_string(),
            needs_setenv: true,
            root_backstop: None,
        }]);
        let text = generate_sudoers_content("bob", &content, false);

        assert!(text.contains("# Managed by Uptrakit"));
        assert!(text.contains("# /usr/bin/apt-get: Install or upgrade an APT package"));
        // SETENV: is emitted when needs_setenv is true.
        assert!(text.contains("bob ALL=(root) NOPASSWD: SETENV: /usr/bin/apt-get"));
        assert!(!text.contains("NOPASSWD: ALL\n"));
    }

    #[test]
    fn generate_sudoers_specific_commands_without_setenv() {
        let content = SudoersContent::SpecificCommands(vec![ResolvedSudoCommand {
            command_path: "/usr/bin/npm".to_string(),
            explanation: "Install or upgrade a global npm package".to_string(),
            needs_setenv: false,
            root_backstop: None,
        }]);
        let text = generate_sudoers_content("bob", &content, false);

        // SETENV: must NOT be present for commands that don't pass env vars.
        assert!(text.contains("bob ALL=(root) NOPASSWD: /usr/bin/npm"));
        assert!(!text.contains("SETENV:"));
    }

    #[test]
    fn generate_sudoers_mixed_setenv_and_no_setenv() {
        let content = SudoersContent::SpecificCommands(vec![
            ResolvedSudoCommand {
                command_path: "/usr/bin/apt-get".to_string(),
                explanation: "Package management".to_string(),
                needs_setenv: true,
                root_backstop: None,
            },
            ResolvedSudoCommand {
                command_path: "/usr/bin/npm".to_string(),
                explanation: "npm management".to_string(),
                needs_setenv: false,
                root_backstop: None,
            },
        ]);
        let text = generate_sudoers_content("deploy", &content, false);

        assert!(text.contains("deploy ALL=(root) NOPASSWD: SETENV: /usr/bin/apt-get"));
        assert!(text.contains("deploy ALL=(root) NOPASSWD: /usr/bin/npm"));
        assert!(!text.contains("NOPASSWD: SETENV: /usr/bin/npm"));
    }

    #[test]
    fn generate_sudoers_specific_commands_no_setenv_in_all_commands() {
        // SETENV: only applies to per-command entries, not AllCommands (which grants ALL anyway).
        let text = generate_sudoers_content("alice", &SudoersContent::AllCommands, false);
        assert!(text.contains("alice ALL=(root) NOPASSWD: ALL"));
        assert!(!text.contains("SETENV:"));
    }

    #[test]
    fn generate_sudoers_header_present_in_all_variants() {
        let all = generate_sudoers_content("u", &SudoersContent::AllCommands, false);
        let specific = generate_sudoers_content(
            "u",
            &SudoersContent::SpecificCommands(vec![ResolvedSudoCommand {
                command_path: "/bin/true".to_string(),
                explanation: "test".to_string(),
                needs_setenv: false,
                root_backstop: None,
            }]),
            false,
        );

        for text in [&all, &specific] {
            assert!(
                text.contains("# Managed by Uptrakit - DO NOT EDIT MANUALLY"),
                "header missing in: {text}"
            );
        }
    }

    #[test]
    fn generate_sudoers_args_suffix_in_command_path() {
        // The command_path field already includes the args_suffix (appended
        // by bootstrap/sync). This test verifies the suffix is rendered verbatim.
        let content = SudoersContent::SpecificCommands(vec![ResolvedSudoCommand {
            command_path: "/usr/bin/apt-get update *".to_string(),
            explanation: "Refresh the APT package index".to_string(),
            needs_setenv: true,
            root_backstop: None,
        }]);
        let text = generate_sudoers_content("alice", &content, false);

        assert!(
            text.contains("alice ALL=(root) NOPASSWD: SETENV: /usr/bin/apt-get update *"),
            "expected full sudoers line with args suffix: {text}"
        );
        assert!(text.contains("/usr/bin/apt-get update *"));
    }

    #[test]
    fn generate_sudoers_multiple_entries_same_binary() {
        // Multiple entries for the same binary (e.g. apt-get update * and
        // apt-get install *) each generate their own sudoers line.
        let content = SudoersContent::SpecificCommands(vec![
            ResolvedSudoCommand {
                command_path: "/usr/bin/apt-get update *".to_string(),
                explanation: "Refresh the APT package index".to_string(),
                needs_setenv: true,
            root_backstop: None,
            },
            ResolvedSudoCommand {
                command_path: "/usr/bin/apt-get install *".to_string(),
                explanation: "Install or upgrade an APT package".to_string(),
                needs_setenv: true,
            root_backstop: None,
            },
            ResolvedSudoCommand {
                command_path: "/usr/bin/apt-get -o Dir::Etc::Preferences=/tmp/uptrakit-apt-batch.pref upgrade *"
                    .to_string(),
                explanation: "Upgrade packages using a pinned preferences file (batch update)".to_string(),
                needs_setenv: true,
            root_backstop: None,
            },
        ]);
        let text = generate_sudoers_content("uptrakit", &content, false);

        assert!(text.contains("uptrakit ALL=(root) NOPASSWD: SETENV: /usr/bin/apt-get update *"));
        assert!(text.contains("uptrakit ALL=(root) NOPASSWD: SETENV: /usr/bin/apt-get install *"));
        assert!(text.contains(
            "uptrakit ALL=(root) NOPASSWD: SETENV: /usr/bin/apt-get -o Dir\\:\\:Etc\\:\\:Preferences\\=/tmp/uptrakit-apt-batch.pref upgrade *"
        ));
        // Should have 3 sudoers lines (one per entry)
        let entry_count = text
            .lines()
            .filter(|l| l.starts_with("uptrakit ALL="))
            .count();
        assert_eq!(entry_count, 3, "expected 3 sudoers entries:\n{text}");
    }

    #[test]
    fn generate_sudoers_setenv_absent_on_restricted_entries() {
        // Restricted entries without needs_setenv must not have SETENV:.
        let content = SudoersContent::SpecificCommands(vec![
            ResolvedSudoCommand {
                command_path: "/usr/bin/pacman -Sy".to_string(),
                explanation: "Pacman sync".to_string(),
                needs_setenv: false,
                root_backstop: None,
            },
            ResolvedSudoCommand {
                command_path: "/usr/bin/pacman -S --noconfirm *".to_string(),
                explanation: "Pacman install".to_string(),
                needs_setenv: false,
                root_backstop: None,
            },
        ]);
        let text = generate_sudoers_content("deploy", &content, false);

        assert!(text.contains("deploy ALL=(root) NOPASSWD: /usr/bin/pacman -Sy"));
        assert!(text.contains("deploy ALL=(root) NOPASSWD: /usr/bin/pacman -S --noconfirm *"));
        assert!(!text.contains("SETENV:"));
    }

    fn refresh_command() -> ResolvedSudoCommand {
        ResolvedSudoCommand::new(
            "/usr/bin/apt-get update *".to_string(),
            "Refresh the APT package index".to_string(),
            true,
            Some(SUDO_REFRESH_BACKSTOP),
        )
    }

    #[test]
    fn generate_specific_commands_renders_timeout_before_tags() {
        let content = SudoersContent::SpecificCommands(vec![refresh_command()]);
        let rendered = generate_sudoers_content("uptrakit", &content, true);
        assert!(rendered.contains(&format!(
            "uptrakit ALL=(root) TIMEOUT={} NOPASSWD: SETENV: /usr/bin/apt-get update *",
            SUDO_REFRESH_BACKSTOP.as_secs()
        )));
    }

    #[test]
    fn generate_specific_commands_omits_timeout_when_unsupported() {
        let content = SudoersContent::SpecificCommands(vec![refresh_command()]);
        let rendered = generate_sudoers_content("uptrakit", &content, false);
        assert!(!rendered.contains("TIMEOUT="));
        assert!(
            rendered.contains("uptrakit ALL=(root) NOPASSWD: SETENV: /usr/bin/apt-get update *")
        );
    }

    #[test]
    fn generate_specific_commands_omits_timeout_without_backstop() {
        let content = SudoersContent::SpecificCommands(vec![ResolvedSudoCommand::new(
            "/usr/bin/apt-get install *".to_string(),
            "Install".to_string(),
            true,
            None,
        )]);
        let rendered = generate_sudoers_content("uptrakit", &content, true);
        assert!(!rendered.contains("TIMEOUT="));
    }

    #[test]
    fn generate_all_commands_never_gets_a_timeout() {
        let rendered = generate_sudoers_content("uptrakit", &SudoersContent::AllCommands, true);
        assert!(!rendered.contains("TIMEOUT="));
    }

    #[test]
    fn sudo_timeout_supported_requires_sudo_version_prefix() {
        let cases = [
            ("Sudo version 1.9.13p3", true),
            ("Sudo version 1.8.19p2", false),
            ("sudo-rs 0.2.8", false),
            ("sudo-rs 2.0.0", false),
            ("", false),
            // Right prefix, but no parseable version token.
            ("Sudo version garbage", false),
            ("Sudo version ", false),
            ("Sudo version", false),
        ];
        for (line, want) in cases {
            assert_eq!(sudo_timeout_supported(line), want, "line: {line:?}");
        }
    }

    #[test]
    fn sudo_timeout_supported_accepts_exact_minimum() {
        assert!(sudo_timeout_supported("Sudo version 1.8.20"));
    }

    #[tokio::test]
    async fn write_sudoers_renders_timeout_when_sudo_supports_it() {
        let content = SudoersContent::SpecificCommands(vec![refresh_command()]);
        let supported = ScriptedRemoteExecutor::new(vec![
            stdout_result("Sudo version 1.9.13p3\n"),
            stdout_result("/usr/sbin/visudo\n"),
            ok_result(),
        ]);
        write_sudoers_file(&supported, "uptrakit", &content, false)
            .await
            .expect("write");
        let cmd = &supported.recorded_calls()[2];
        assert!(cmd.contains("TIMEOUT=730 NOPASSWD:"), "{cmd}");

        let failed_probe = ScriptedRemoteExecutor::new(vec![
            err_result("sudo: not found"),
            stdout_result("/usr/sbin/visudo\n"),
            ok_result(),
        ]);
        write_sudoers_file(&failed_probe, "uptrakit", &content, false)
            .await
            .expect("write");
        let cmd = &failed_probe.recorded_calls()[2];
        assert!(!cmd.contains("TIMEOUT="), "{cmd}");
    }

    #[tokio::test]
    async fn probe_rejects_sudo_rs_and_unparseable_output() {
        for out in ["sudo-rs 0.2.8\n", "garbage\n", ""] {
            let exec = ScriptedRemoteExecutor::new([stdout_result(out)]);
            assert!(!probe_sudo_timeout_support(&exec).await, "{out:?}");
        }
        let exec = ScriptedRemoteExecutor::new([stdout_result("Sudo version 1.9.13p3\n")]);
        assert!(probe_sudo_timeout_support(&exec).await);
        assert_eq!(
            exec.recorded_calls(),
            vec!["env LC_ALL=C sudo -V".to_string()]
        );
    }

    // ── verify_sudoers ──────────────────────────────────────────────────

    const SUDO_NEW: &str = "Sudo version 1.9.13p3\n";
    const SUDO_OLD: &str = "Sudo version 1.8.19p2\n";

    fn refresh_entry() -> SudoCommandEntry {
        SudoCommandEntry::new("apt-get", "Refresh the APT package index")
            .with_args_suffix("update *")
            .with_root_backstop(SUDO_REFRESH_BACKSTOP)
    }

    fn install_entry() -> SudoCommandEntry {
        SudoCommandEntry::new("apt-get", "Install or upgrade an APT package")
            .with_args_suffix("install *")
    }

    #[tokio::test]
    async fn verify_sudoers_tells_refresh_and_install_entries_apart() {
        let exec = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_NEW),
            stdout_result("/usr/bin/apt-get\n"),
            stdout_result("/usr/bin/apt-get\n"),
        ]);
        let grants = "    (root) SETENV: NOPASSWD: /usr/bin/apt-get install *\n";
        let delta = verify_sudoers(&exec, grants, &[refresh_entry(), install_entry()])
            .await
            .expect("verify");
        assert_eq!(
            delta.missing_commands,
            vec!["/usr/bin/apt-get update *".to_string()]
        );
        assert!(delta.missing_timeouts.is_empty());
    }

    #[tokio::test]
    async fn verify_sudoers_reports_missing_timeout_only_when_supported() {
        let grants = "    (root) SETENV: NOPASSWD: /usr/bin/apt-get update *\n";
        let new = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_NEW),
            stdout_result("/usr/bin/apt-get\n"),
        ]);
        let delta = verify_sudoers(&new, grants, &[refresh_entry()])
            .await
            .expect("verify");
        assert_eq!(
            delta.missing_timeouts,
            vec!["/usr/bin/apt-get update *".to_string()]
        );
        assert!(delta.missing_commands.is_empty());

        let old = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_OLD),
            stdout_result("/usr/bin/apt-get\n"),
        ]);
        let delta = verify_sudoers(&old, grants, &[refresh_entry()])
            .await
            .expect("verify");
        assert!(delta.is_empty(), "{delta:?}");
    }

    #[tokio::test]
    async fn verify_sudoers_accepts_matching_timeout_grant() {
        let ok = "    (root) TIMEOUT=730 SETENV: NOPASSWD: /usr/bin/apt-get update *\n";
        let exec = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_NEW),
            stdout_result("/usr/bin/apt-get\n"),
        ]);
        let delta = verify_sudoers(&exec, ok, &[refresh_entry()])
            .await
            .expect("verify");
        assert!(delta.is_empty(), "{delta:?}");

        let near = "    (root) TIMEOUT=7300 SETENV: NOPASSWD: /usr/bin/apt-get update *\n";
        let exec = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_NEW),
            stdout_result("/usr/bin/apt-get\n"),
        ]);
        let delta = verify_sudoers(&exec, near, &[refresh_entry()])
            .await
            .expect("verify");
        assert_eq!(
            delta.missing_timeouts,
            vec!["/usr/bin/apt-get update *".to_string()]
        );
    }

    #[tokio::test]
    async fn verify_sudoers_skips_unresolved_command() {
        let exec = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_NEW),
            RemoteCommandResult {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: 1,
            },
        ]);
        let delta = verify_sudoers(&exec, "", &[refresh_entry()])
            .await
            .expect("verify");
        assert!(delta.is_empty(), "{delta:?}");
    }

    #[tokio::test]
    async fn verify_sudoers_accepts_blanket_all_grant() {
        let exec = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_NEW),
            stdout_result("/usr/bin/apt-get\n"),
        ]);
        let delta = verify_sudoers(&exec, "    (root) NOPASSWD: ALL\n", &[refresh_entry()])
            .await
            .expect("verify");
        assert!(delta.missing_commands.is_empty());
        assert_eq!(
            delta.missing_timeouts,
            vec!["/usr/bin/apt-get update *".to_string()]
        );
    }

    #[tokio::test]
    async fn verify_sudoers_reports_grants_that_need_a_password() {
        for grants in [
            "    (ALL : ALL) ALL\n",
            "    (root) TIMEOUT=730 /usr/bin/apt-get update *\n",
        ] {
            let exec = ScriptedRemoteExecutor::new([
                stdout_result(SUDO_NEW),
                stdout_result("/usr/bin/apt-get\n"),
            ]);
            let delta = verify_sudoers(&exec, grants, &[refresh_entry()])
                .await
                .expect("verify");
            assert_eq!(
                delta.missing_commands,
                vec!["/usr/bin/apt-get update *".to_string()],
                "{grants}"
            );
        }
    }

    async fn refresh_delta(grants: &str) -> SudoersDelta {
        let exec = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_NEW),
            stdout_result("/usr/bin/apt-get\n"),
        ]);
        verify_sudoers(&exec, grants, &[refresh_entry()])
            .await
            .expect("verify")
    }

    #[tokio::test]
    async fn verify_sudoers_accepts_each_root_runas_form() {
        for runas in ["(root)", "(ALL)", "(ALL : ALL)"] {
            for spec in ["/usr/bin/apt-get update *", "ALL"] {
                let grants = format!("    {runas} TIMEOUT=730 NOPASSWD: {spec}\n");
                let delta = refresh_delta(&grants).await;
                assert!(delta.is_empty(), "{grants}: {delta:?}");
            }
        }
    }

    /// The agent runs `sudo -n <command>`, which asks for root. A grant for
    /// another user, or in a form the check does not know, permits nothing.
    #[tokio::test]
    async fn verify_sudoers_rejects_grants_that_are_not_for_root() {
        for runas in [
            "(postgres)",
            "(postgres : postgres)",
            "(ALL, !root)",
            "(rooty)",
            "(root",
            "(postgres) (root)",
            "",
        ] {
            for spec in ["/usr/bin/apt-get update *", "ALL"] {
                let grants = format!("    {runas} TIMEOUT=730 NOPASSWD: {spec}\n");
                assert_eq!(
                    refresh_delta(&grants).await.missing_commands,
                    vec!["/usr/bin/apt-get update *".to_string()],
                    "{grants}"
                );
            }
        }
    }

    #[tokio::test]
    async fn verify_sudoers_finds_the_root_grant_after_another_users_grant() {
        for spec in ["/usr/bin/apt-get update *", "ALL"] {
            let grants = format!(
                "    (postgres) NOPASSWD: {spec}\n    (root) TIMEOUT=730 NOPASSWD: {spec}\n"
            );
            let delta = refresh_delta(&grants).await;
            assert!(delta.is_empty(), "{grants}: {delta:?}");
        }
    }

    /// sudoers(5): "Where there are multiple matches, the last match is used".
    #[tokio::test]
    async fn verify_sudoers_judges_the_last_matching_grant() {
        const SPEC: &str = "/usr/bin/apt-get update *";
        let with = |spec: &str| format!("    (root) TIMEOUT=730 NOPASSWD: {spec}\n");
        let without = |spec: &str| format!("    (root) NOPASSWD: {spec}\n");
        let password = |spec: &str| format!("    (ALL : ALL) {spec}\n");
        for first in [SPEC, "ALL"] {
            for last in [SPEC, "ALL"] {
                let grants = without(first) + &with(last);
                let delta = refresh_delta(&grants).await;
                assert!(delta.is_empty(), "{grants}: {delta:?}");

                let grants = password(first) + &with(last);
                let delta = refresh_delta(&grants).await;
                assert!(delta.is_empty(), "{grants}: {delta:?}");

                let grants = with(first) + &without(last);
                let delta = refresh_delta(&grants).await;
                assert_eq!(delta.missing_timeouts, vec![SPEC], "{grants}");
                assert!(delta.missing_commands.is_empty(), "{grants}: {delta:?}");

                let grants = with(first) + &password(last);
                let delta = refresh_delta(&grants).await;
                assert_eq!(delta.missing_commands, vec![SPEC], "{grants}");
            }
        }
    }

    #[tokio::test]
    async fn verify_sudoers_uses_helper_install_path_without_resolving() {
        let entry =
            SudoCommandEntry::new("uptrakit-phs-version", "PHS version helper").with_helper_script(
                SudoHelperScript::new("/usr/local/bin/uptrakit-phs-version", "#!/bin/sh\n"),
            );
        let exec = ScriptedRemoteExecutor::new([stdout_result(SUDO_NEW)]);
        let delta = verify_sudoers(&exec, "", &[entry]).await.expect("verify");
        assert_eq!(
            delta.missing_commands,
            vec!["/usr/local/bin/uptrakit-phs-version".to_string()]
        );
        assert_eq!(
            exec.recorded_calls(),
            vec!["env LC_ALL=C sudo -V".to_string()]
        );
    }

    /// Executor whose every command fails to execute at all.
    struct FailingRemoteExecutor;

    #[async_trait]
    impl RemoteExecutor for FailingRemoteExecutor {
        async fn exec_command(
            &self,
            _command: &str,
        ) -> uptrakit_command::Result<RemoteCommandResult> {
            Err(rootcause::report!(uptrakit_command::CommandError::TimedOut))
        }
    }

    #[test]
    fn from_entry_carries_the_declared_explanation_setenv_and_backstop() {
        let entry = SudoCommandEntry::new("apt-get", "Refresh the APT package index")
            .with_setenv()
            .with_root_backstop(SUDO_REFRESH_BACKSTOP);
        let cmd = ResolvedSudoCommand::from_entry("/usr/bin/apt-get update *".to_string(), &entry);
        assert_eq!(cmd.command_path, "/usr/bin/apt-get update *");
        assert_eq!(cmd.explanation, "Refresh the APT package index");
        assert!(cmd.needs_setenv);
        // 730 s = 600 s default budget + 10 s kill grace + 120 s slack.
        assert_eq!(cmd.root_backstop, Some(std::time::Duration::from_secs(730)));
        let plain = ResolvedSudoCommand::from_entry(
            "/usr/bin/npm".to_string(),
            &SudoCommandEntry::new("npm", "npm"),
        );
        assert_eq!(plain.root_backstop, None);
        assert!(!plain.needs_setenv);
    }

    #[tokio::test]
    async fn probe_is_false_when_sudo_v_cannot_execute() {
        assert!(!probe_sudo_timeout_support(&FailingRemoteExecutor).await);
    }

    #[tokio::test]
    async fn probe_is_false_on_nonzero_exit_even_with_a_supported_version() {
        let exec = ScriptedRemoteExecutor::new([RemoteCommandResult {
            stdout: SUDO_NEW.to_string(),
            stderr: String::new(),
            exit_code: 1,
        }]);
        assert!(!probe_sudo_timeout_support(&exec).await);
    }

    #[tokio::test]
    async fn probe_reads_the_first_line_only() {
        // The supported version is on a later line; the first line names
        // another implementation, so the probe must say no.
        let exec =
            ScriptedRemoteExecutor::new([stdout_result("sudo-rs 0.2.8\nSudo version 1.9.13p3\n")]);
        assert!(!probe_sudo_timeout_support(&exec).await);
        // And the converse: a supported first line wins over a later one.
        let exec =
            ScriptedRemoteExecutor::new([stdout_result("Sudo version 1.9.13p3\nsudo-rs 0.2.8\n")]);
        assert!(probe_sudo_timeout_support(&exec).await);
    }

    #[test]
    fn delta_is_empty_only_when_both_lists_are_empty() {
        assert!(SudoersDelta::default().is_empty());
        let only_commands = SudoersDelta {
            missing_commands: vec!["/usr/bin/apt-get update *".to_string()],
            missing_timeouts: vec![],
        };
        assert!(!only_commands.is_empty());
        let only_timeouts = SudoersDelta {
            missing_commands: vec![],
            missing_timeouts: vec!["/usr/bin/apt-get update *".to_string()],
        };
        assert!(!only_timeouts.is_empty());
    }

    #[tokio::test]
    async fn verify_sudoers_propagates_a_resolver_execution_error() {
        let result = verify_sudoers(&FailingRemoteExecutor, "", &[refresh_entry()]).await;
        assert!(
            result.is_err(),
            "a failed `command -v` must not read as clean"
        );
    }

    #[tokio::test]
    async fn verify_sudoers_keeps_checking_after_an_unresolved_entry() {
        let exec = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_NEW),
            RemoteCommandResult {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: 1,
            },
            stdout_result("/usr/bin/apt-get\n"),
        ]);
        // First entry does not resolve; the second one has no grant.
        let delta = verify_sudoers(&exec, "", &[refresh_entry(), install_entry()])
            .await
            .expect("verify");
        assert_eq!(
            delta.missing_commands,
            vec!["/usr/bin/apt-get install *".to_string()]
        );
    }

    #[test]
    fn for_helper_names_the_install_path_not_the_command() {
        let helper = SudoHelperScript::new("/usr/local/sbin/uptrakit-helper", "#!/bin/sh\n");
        let entry =
            SudoCommandEntry::new("helper-cmd", "Run the helper").with_helper_script(helper);
        let helper = entry.helper_script.as_ref().expect("helper declared");
        let resolved = ResolvedSudoCommand::for_helper(helper, &entry);
        assert_eq!(resolved.command_path, "/usr/local/sbin/uptrakit-helper");
        assert_eq!(resolved.explanation, "Run the helper");
    }

    #[test]
    fn for_resolved_path_names_the_resolved_path_with_the_args_suffix() {
        let with_suffix = SudoCommandEntry::new("apt-get", "Refresh").with_args_suffix("update *");
        assert_eq!(
            ResolvedSudoCommand::for_resolved_path("/usr/bin/apt-get".to_string(), &with_suffix)
                .command_path,
            "/usr/bin/apt-get update *"
        );
        let bare = SudoCommandEntry::new("npm", "Manage npm");
        assert_eq!(
            ResolvedSudoCommand::for_resolved_path("/usr/bin/npm".to_string(), &bare).command_path,
            "/usr/bin/npm"
        );
    }

    #[tokio::test]
    async fn verify_sudoers_matches_an_entry_without_args_suffix_by_bare_path() {
        let exec =
            ScriptedRemoteExecutor::new([stdout_result(SUDO_NEW), stdout_result("/usr/bin/npm\n")]);
        let entry = SudoCommandEntry::new("npm", "Manage global npm packages");
        let delta = verify_sudoers(&exec, "    (root) NOPASSWD: /usr/bin/npm\n", &[entry])
            .await
            .expect("verify");
        assert!(delta.is_empty(), "{delta:?}");
    }

    /// Grants hold the escaped spec as `generate_sudoers_content` writes it
    /// (`,`, `:`, `=`, `\\` get a backslash), so verification must compare
    /// against the escaped rendering, not the raw command text.
    #[tokio::test]
    async fn verify_sudoers_matches_a_grant_with_escaped_args() {
        let exec = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_NEW),
            stdout_result("/usr/bin/apt-get\n"),
        ]);
        let entry = SudoCommandEntry::new("apt-get", "Refresh with an option")
            .with_args_suffix("-o Dpkg::Options=x update *");
        // `Dpkg::Options=x` escaped: each `:` and the `=` gets one backslash.
        let grants = "    (root) NOPASSWD: /usr/bin/apt-get -o Dpkg\\:\\:Options\\=x update *\n";
        let delta = verify_sudoers(&exec, grants, &[entry])
            .await
            .expect("verify");
        assert!(delta.is_empty(), "{delta:?}");
    }

    #[tokio::test]
    async fn verify_sudoers_matches_a_grant_line_with_trailing_whitespace() {
        let exec =
            ScriptedRemoteExecutor::new([stdout_result(SUDO_NEW), stdout_result("/usr/bin/npm\n")]);
        let entry = SudoCommandEntry::new("npm", "Manage global npm packages");
        let delta = verify_sudoers(&exec, "    (root) NOPASSWD: /usr/bin/npm  \t\n", &[entry])
            .await
            .expect("verify");
        assert!(delta.is_empty(), "{delta:?}");
    }

    /// A command path that merely ends in the letters `ALL` is not a blanket
    /// `ALL` grant: the blanket form needs the separating space.
    #[tokio::test]
    async fn verify_sudoers_does_not_treat_a_path_ending_in_all_as_blanket() {
        let exec =
            ScriptedRemoteExecutor::new([stdout_result(SUDO_NEW), stdout_result("/usr/bin/npm\n")]);
        let entry = SudoCommandEntry::new("npm", "Manage global npm packages");
        let grants = "    (root) NOPASSWD: /usr/local/bin/FIREWALL\n";
        let delta = verify_sudoers(&exec, grants, &[entry])
            .await
            .expect("verify");
        assert_eq!(delta.missing_commands, vec!["/usr/bin/npm".to_string()]);
    }

    /// A grant for another command does not count, also when its arguments end
    /// with the word `ALL` or with the text of the declared spec.
    #[tokio::test]
    async fn verify_sudoers_does_not_match_the_arguments_of_another_command() {
        for spec in [
            "/usr/local/bin/backup ALL",
            "/usr/local/bin/backup MODE=full ALL",
            "/usr/local/bin/backup a\\, ALL",
            "/opt/a\\=b ALL",
            "sudoedit ALL",
            "/usr/local/bin/wrap /usr/bin/apt-get update *",
            "/usr/bin/true, /usr/local/bin/wrap /usr/bin/apt-get update *",
        ] {
            let grants = format!("    (root) TIMEOUT=730 NOPASSWD: {spec}\n");
            assert_eq!(
                refresh_delta(&grants).await.missing_commands,
                vec!["/usr/bin/apt-get update *".to_string()],
                "{grants}"
            );
        }
    }

    /// The cases of the grant decision. sudo 1.9.13p3 decides them in the same
    /// way, except where a comment says that the check cannot evaluate a grant.
    /// The declared entry is `apt-get update *` with `SETENV:` and
    /// the root backstop. `MANAGED` is the line that `bootstrap-host` writes.
    #[tokio::test]
    async fn verify_sudoers_decides_each_grant_as_sudo_does() {
        const SPEC: &str = "/usr/bin/apt-get update *";
        const MANAGED: &str = "(root) TIMEOUT=730 SETENV: NOPASSWD: /usr/bin/apt-get update *";
        const GOOD: &str = "TIMEOUT=730 SETENV: NOPASSWD:";
        #[derive(Debug, PartialEq)]
        enum Drift {
            No,
            Command,
            Timeout,
        }
        use Drift::{Command, No, Timeout};
        let after = |later: &str| format!("{MANAGED}\n    (root) {later}");
        let list = |commands: &str| format!("(root) {GOOD} {commands}");
        let cases = [
            // One grant.
            (MANAGED.to_string(), No),
            (String::new(), Command),
            // SETENV: sudo refuses the inline variables without the tag. Only
            // `ALL` implies it.
            ("(root) TIMEOUT=730 NOPASSWD: /usr/bin/apt-get update *".into(), Command),
            ("(root) TIMEOUT=730 NOPASSWD: ALL".into(), No),
            ("(root) TIMEOUT=730 NOSETENV: NOPASSWD: ALL".into(), Command),
            ("(root) NOPASSWD: ALL".into(), Timeout),
            // A wider grant covers the declared arguments, a narrower one does
            // not.
            (list("/usr/bin/apt-get"), No),
            (list("/usr/bin/apt-get *"), No),
            (list("/usr/bin/apt-get up*"), No),
            (list("/usr/bin/apt-get [tu]pdate *"), No),
            (list("/usr/bin/apt-get [t-v]pdate *"), No),
            (list("/usr/bin/apt-get []u-]pdate *"), No),
            (list("/usr/bin/apt-get [!a-t]pdate *"), No),
            (list("/usr/bin/apt-get [!]x]pdate *"), No),
            (list("/usr/bin/apt-get updat\\? *"), Command),
            (list("/usr/bin/apt-get ?pdate *"), No),
            (list("/usr/bin/apt-ge?"), No),
            (list("/usr/bin/"), No),
            (list("/usr/bin/apt-get update"), Command),
            (list("/usr/bin/apt-get update -q"), Command),
            (list("/usr/bin/apt-get \"\""), Command),
            (list("/usr/bin/apt-get install *"), Command),
            (list("/usr/bin/apt-get [!u]pdate *"), Command),
            (list("/usr/bin/apt-get [a-t]pdate *"), Command),
            (list("/usr/bin/apt-get \\*"), Command),
            (list("/usr/"), Command),
            (list("/usr/*"), Command),
            // The last match wins.
            (after("/usr/bin/apt-get"), Command),
            (after("/usr/bin/apt-get *"), Command),
            (after("/usr/bin/apt-ge[st]"), Command),
            (after("NOPASSWD: /usr/bin/apt-get"), Command),
            (after("SETENV: NOPASSWD: /usr/bin/apt-get"), Timeout),
            (after(&format!("{GOOD} /usr/bin/apt-get")), No),
            (after("NOPASSWD: ALL"), Timeout),
            (after("ALL"), Command),
            // A grant for other arguments decides nothing.
            (after("/usr/bin/apt-get install *"), No),
            (after("/usr/bin/apt-get \"\""), No),
            (after("/usr/bin/apt-get update"), No),
            (after("/usr/bin/apt-cache"), No),
            // A denial counts only when it matches the command.
            (after("!/usr/bin/apt-get"), Command),
            (after("!/usr/bin/apt-get up*"), Command),
            (after("!/usr/bin/"), Command),
            (after("!/usr/bin/apt-ge[st]"), Command),
            (after("!/usr/bin/apt-get remove *"), No),
            (after("!/usr/bin/apt-get \"\""), No),
            (after("!/opt/x/"), No),
            (after("!/usr/"), No),
            (after("!/usr/*"), No),
            (after("!/usr/bin/z*"), No),
            // A grant that covers a part of the arguments decides that part.
            (after("!/usr/bin/apt-get update -q"), Command),
            (after("/usr/bin/apt-get update -q"), Command),
            (after(&format!("{GOOD} /usr/bin/apt-get update -q")), No),
            (after("SETENV: NOPASSWD: /usr/bin/apt-get update -q"), Timeout),
            (
                after(&format!(
                    "!/usr/bin/apt-get update -q\n    (root) {GOOD} /usr/bin/apt-get update -q"
                )),
                No,
            ),
            // sudo prints a list as one line, and an item inherits the tags and
            // the timeout of the item before it.
            (list("/usr/bin/true, /usr/bin/apt-get update *"), No),
            (list("/usr/bin/apt-get update *, /usr/bin/true"), No),
            (list("/usr/bin/true, PASSWD: /usr/bin/apt-get update *"), Command),
            (list("/usr/bin/true, NOSETENV: /usr/bin/apt-get update *"), Command),
            (list("/usr/bin/true, TIMEOUT=50 /usr/bin/apt-get update *"), Timeout),
            (list("/usr/bin/apt-get update *, PASSWD: /usr/bin/true"), No),
            (list("/usr/bin/apt-get update *, !/usr/bin/apt-get"), Command),
            (list("/usr/bin/apt-get update *, PASSWD: ALL"), Command),
            (
                "(root) PASSWD: /usr/bin/true, TIMEOUT=730 SETENV: NOPASSWD: /usr/bin/apt-get update *"
                    .into(),
                No,
            ),
            // `ALL` implies SETENV: for itself and not for the next item.
            (
                "(root) TIMEOUT=730 NOPASSWD: ALL, /usr/bin/apt-get update *".into(),
                Command,
            ),
            // The check cannot evaluate a regular expression or a digest. Such
            // a grant is no proof, and such a denial counts.
            (list("/usr/bin/apt-get ^update .*$"), Command),
            (after(&format!("{GOOD} /usr/bin/apt-get ^update .*$")), No),
            (after("!/usr/bin/apt-get ^update .*$"), Command),
            (after("/usr/bin/apt-get ^update .*$"), Command),
            (after("SETENV: NOPASSWD: /usr/bin/apt-get ^update .*$"), Timeout),
            (after("!^/usr/bin/apt.*$"), Command),
            (after("!/usr/bin/apt-get [[\\:alpha\\:]]*"), Command),
            (after("sha224:118187da8364d490b4a7debbf483004e8f3e053ec954309de2c41a25 !/usr/bin/apt-get"), Command),
            (after("sha224:118187da8364d490b4a7debbf483004e8f3e053ec954309de2c41a25 !/usr/bin/true"), No),
            (after("sha224:118187da8364d490b4a7debbf483004e8f3e053ec954309de2c41a25 /usr/bin/apt-get"), Command),
            (after("sha224:118187da8364d490b4a7debbf483004e8f3e053ec954309de2c41a25 ALL"), Command),
            (after("sha224:118187da8364d490b4a7debbf483004e8f3e053ec954309de2c41a25, sha256:7eb0af386085bf9da30f0f4c7a3fdce7086f0fb0fedb1a6cfb288a254619afb8 !ALL"), Command),
            (list("sha224:118187da8364d490b4a7debbf483004e8f3e053ec954309de2c41a25 /usr/bin/true, /usr/bin/apt-get update *"), No),
            (list("sha224:118187da8364d490b4a7debbf483004e8f3e053ec954309de2c41a25 /usr/bin/apt-get"), Command),
        ];
        for (grants, expected) in cases {
            let exec = ScriptedRemoteExecutor::new([
                stdout_result(SUDO_NEW),
                stdout_result("/usr/bin/apt-get\n"),
            ]);
            let delta = verify_sudoers(
                &exec,
                &format!("    {grants}\n"),
                &[refresh_entry().with_setenv()],
            )
            .await
            .expect("verify");
            let got = match (&*delta.missing_commands, &*delta.missing_timeouts) {
                ([], []) => No,
                ([command], []) if command == SPEC => Command,
                ([], [command]) if command == SPEC => Timeout,
                other => panic!("{grants}: {other:?}"),
            };
            assert_eq!(got, expected, "{grants}");
        }
    }

    /// An entry without `args_suffix` permits every argument, so a grant for
    /// the call without arguments does not cover it.
    #[tokio::test]
    async fn verify_sudoers_reads_an_entry_without_arguments_as_all_arguments() {
        for (grants, missing) in [
            ("    (root) NOPASSWD: /usr/bin/npm\n", false),
            ("    (root) NOPASSWD: /usr/bin/npm *\n", false),
            ("    (root) NOPASSWD: /usr/bin/npm \"\"\n", true),
            ("    (root) NOPASSWD: /usr/bin/npm install *\n", true),
        ] {
            let exec = ScriptedRemoteExecutor::new([
                stdout_result(SUDO_NEW),
                stdout_result("/usr/bin/npm\n"),
            ]);
            let entry = SudoCommandEntry::new("npm", "Manage global npm packages");
            let delta = verify_sudoers(&exec, grants, &[entry])
                .await
                .expect("verify");
            assert_eq!(!delta.missing_commands.is_empty(), missing, "{grants}");
        }
    }

    /// sudo uses the last match, also when it denies the command or stands in
    /// a list. An earlier grant does not count then.
    #[tokio::test]
    async fn verify_sudoers_does_not_pass_a_grant_that_a_later_line_overrides() {
        const SPEC: &str = "/usr/bin/apt-get update *";
        for first in [SPEC, "ALL"] {
            for later in [
                "!/usr/bin/apt-get update *",
                "NOPASSWD: !/usr/bin/apt-get",
                "!/usr/bin/apt-ge?",
                "!/usr/bin/*",
                "!/usr/bin/",
                "!ALL",
                "PASSWD: /usr/bin/apt-get update *, /usr/bin/true",
                "NOPASSWD: /usr/bin/true, PASSWD: ALL",
                "NOPASSWD: /usr/bin/true, !/usr/bin/apt-get",
            ] {
                let grants =
                    format!("    (root) TIMEOUT=730 NOPASSWD: {first}\n    (root) {later}\n");
                assert_eq!(
                    refresh_delta(&grants).await.missing_commands,
                    vec![SPEC],
                    "{grants}"
                );
            }
            for later in [
                "(root) !/usr/bin/su",
                "(root) PASSWD: /usr/bin/true, /usr/bin/false",
                "(root) PASSWD: /usr/local/bin/backup a\\, ALL",
                "(postgres) !ALL",
            ] {
                let grants = format!("    (root) TIMEOUT=730 NOPASSWD: {first}\n    {later}\n");
                let delta = refresh_delta(&grants).await;
                assert!(delta.is_empty(), "{grants}: {delta:?}");
            }
        }
    }

    #[tokio::test]
    async fn verify_sudoers_does_not_match_a_grant_for_a_longer_path() {
        // `/opt/x/usr/bin/apt-get update *` ends with the declared spec text
        // but is a different command: the match needs a separating space.
        let exec = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_NEW),
            stdout_result("/usr/bin/apt-get\n"),
        ]);
        let grants = "    (root) NOPASSWD: /opt/x/usr/bin/apt-get update *\n";
        let delta = verify_sudoers(&exec, grants, &[refresh_entry()])
            .await
            .expect("verify");
        assert_eq!(
            delta.missing_commands,
            vec!["/usr/bin/apt-get update *".to_string()]
        );
    }

    #[tokio::test]
    async fn verify_sudoers_reads_comma_separated_options() {
        let exec = ScriptedRemoteExecutor::new([
            stdout_result(SUDO_NEW),
            stdout_result("/usr/bin/apt-get\n"),
        ]);
        let grants =
            "    (root) TIMEOUT=730,SETENV: LOG_OUTPUT: NOPASSWD: /usr/bin/apt-get update *\n";
        let delta = verify_sudoers(&exec, grants, &[refresh_entry()])
            .await
            .expect("verify");
        assert!(delta.is_empty(), "{delta:?}");
    }

    #[test]
    fn escape_sudoers_arg_token_escapes_sudoers_special_chars() {
        assert_eq!(
            escape_sudoers_arg_token("Dir::Etc::Preferences=/tmp/uptrakit-apt-batch.pref"),
            "Dir\\:\\:Etc\\:\\:Preferences\\=/tmp/uptrakit-apt-batch.pref"
        );
        assert_eq!(escape_sudoers_arg_token("^caret"), "\\^caret");
        assert_eq!(escape_sudoers_arg_token(r"foo\bar"), r"foo\\bar");
    }

    #[test]
    fn escape_sudoers_arg_token_leaves_wildcards_untouched() {
        assert_eq!(escape_sudoers_arg_token("*"), "*");
        assert_eq!(escape_sudoers_arg_token("stop"), "stop");
        assert_eq!(escape_sudoers_arg_token("/etc/*.conf"), "/etc/*.conf");
    }

    #[test]
    fn render_sudoers_command_spec_preserves_wildcards_in_middle() {
        assert_eq!(
            render_sudoers_command_spec("/usr/sbin/qm guest cmd * network-get-interfaces"),
            "/usr/sbin/qm guest cmd * network-get-interfaces"
        );
        assert_eq!(
            render_sudoers_command_spec("/usr/sbin/pct exec *"),
            "/usr/sbin/pct exec *"
        );
    }

    #[test]
    fn generate_sudoers_specific_commands_escapes_literal_tokens() {
        let content = SudoersContent::SpecificCommands(vec![ResolvedSudoCommand {
            command_path:
                "/usr/bin/apt-get -o Dir::Etc::Preferences=/tmp/uptrakit-apt-batch.pref upgrade *"
                    .to_string(),
            explanation: "Upgrade packages using a pinned preferences file (batch update)"
                .to_string(),
            needs_setenv: true,
            root_backstop: None,
        }]);
        let text = generate_sudoers_content("uptrakit", &content, false);

        assert!(text.contains(
            "uptrakit ALL=(root) NOPASSWD: SETENV: /usr/bin/apt-get -o Dir\\:\\:Etc\\:\\:Preferences\\=/tmp/uptrakit-apt-batch.pref upgrade *"
        ));
    }

    // ── ensure_docker_group_membership ──────────────────────────────────

    use std::collections::VecDeque;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use uptrakit_command::RemoteCommandResult;

    /// Scripted mock executor: returns pre-programmed [`RemoteCommandResult`]
    /// values in FIFO order for each `exec_command` call.
    struct ScriptedRemoteExecutor {
        results: Mutex<VecDeque<RemoteCommandResult>>,
        calls: Mutex<Vec<String>>,
    }

    impl ScriptedRemoteExecutor {
        fn new(results: impl IntoIterator<Item = RemoteCommandResult>) -> Self {
            Self {
                results: Mutex::new(results.into_iter().collect()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn recorded_calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl RemoteExecutor for ScriptedRemoteExecutor {
        async fn exec_command(
            &self,
            command: &str,
        ) -> uptrakit_command::Result<RemoteCommandResult> {
            self.calls.lock().unwrap().push(command.to_string());
            let result = self
                .results
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(RemoteCommandResult {
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: 0,
                });
            Ok(result)
        }
    }

    fn ok_result() -> RemoteCommandResult {
        RemoteCommandResult {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: 0,
        }
    }

    fn err_result(stderr: &str) -> RemoteCommandResult {
        RemoteCommandResult {
            stdout: String::new(),
            stderr: stderr.to_string(),
            exit_code: 1,
        }
    }

    fn stdout_result(stdout: &str) -> RemoteCommandResult {
        RemoteCommandResult {
            stdout: stdout.to_string(),
            stderr: String::new(),
            exit_code: 0,
        }
    }

    // ── write_sudoers_file ──────────────────────────────────────────────

    #[tokio::test]
    async fn write_sudoers_validates_before_activation() {
        let executor = ScriptedRemoteExecutor::new(vec![
            err_result("sudo: not found"),       // sudo -V
            stdout_result("/usr/sbin/visudo\n"), // command -v visudo
            ok_result(),                         // combined write+validate+move
        ]);
        write_sudoers_file(&executor, "uptrakit", &SudoersContent::AllCommands, false)
            .await
            .expect("write");
        let calls = executor.recorded_calls();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0], "env LC_ALL=C sudo -V");
        assert!(calls[1].contains("command -v"));
        let cmd = &calls[2];
        // Ordering inside the single compound command: write → chmod → validate → activate.
        let tee = cmd.find("tee ").expect("tee present");
        let chmod = cmd.find("chmod 440").expect("chmod present");
        let visudo = cmd.find("visudo").expect("visudo present");
        let mv = cmd.find(" mv ").expect("mv present");
        assert!(
            tee < chmod && chmod < visudo && visudo < mv,
            "order write→chmod→validate→activate: {cmd}"
        );
        assert!(cmd.contains(".tmp"), "writes to temp file: {cmd}");
        assert!(cmd.contains("rm -f"), "cleans up on failure: {cmd}");
        // NOTE: cannot assert `!cmd.contains("sudo ")` — "visudo " matches that substring.
        assert!(
            !cmd.contains("sudo tee") && !cmd.contains("sudo mv"),
            "non-privileged has no sudo prefix: {cmd}"
        );
    }

    #[tokio::test]
    async fn write_sudoers_privileged_prefixes_sudo() {
        let executor = ScriptedRemoteExecutor::new(vec![
            err_result("sudo: not found"),
            stdout_result("/usr/sbin/visudo\n"),
            ok_result(),
        ]);
        write_sudoers_file(&executor, "uptrakit", &SudoersContent::AllCommands, true)
            .await
            .expect("write");
        let cmd = &executor.recorded_calls()[2];
        assert!(cmd.contains("sudo tee"), "{cmd}");
        assert!(cmd.contains("sudo mv"), "{cmd}");
    }

    #[tokio::test]
    async fn write_sudoers_falls_back_to_default_visudo_path() {
        let executor = ScriptedRemoteExecutor::new(vec![
            err_result("sudo: not found"), // sudo -V
            err_result("not found"),       // command -v visudo fails
            ok_result(),
        ]);
        write_sudoers_file(&executor, "uptrakit", &SudoersContent::AllCommands, false)
            .await
            .expect("write");
        let cmd = &executor.recorded_calls()[2];
        assert!(cmd.contains("/usr/sbin/visudo"), "{cmd}");
    }

    #[tokio::test]
    async fn write_sudoers_failure_returns_error() {
        let executor = ScriptedRemoteExecutor::new(vec![
            err_result("sudo: not found"),
            stdout_result("/usr/sbin/visudo\n"),
            err_result("syntax error near line 3"),
        ]);
        let err = write_sudoers_file(&executor, "uptrakit", &SudoersContent::AllCommands, false)
            .await
            .expect_err("must fail");
        assert!(format!("{err:?}").contains("syntax error"), "{err:?}");
    }

    #[tokio::test]
    async fn detect_sudo_available_uses_sudo_list_probe() {
        let exec = ScriptedRemoteExecutor::new([ok_result()]);

        let result = detect_sudo_available(&exec).await;

        assert!(result.expect("sudo detection should succeed"));
        let calls = exec.recorded_calls();
        assert_eq!(calls, vec!["sudo -n -l".to_string()]);
    }

    #[tokio::test]
    async fn docker_group_absent_returns_ok_no_usermod() {
        // getent exits non-zero → group absent
        let exec = ScriptedRemoteExecutor::new([err_result("docker: no such group")]);

        let result = ensure_docker_group_membership(&exec, "uptrakit", false).await;

        assert!(result.is_ok());
        let calls = exec.recorded_calls();
        assert_eq!(calls.len(), 1, "only getent should be called");
        assert!(calls[0].contains("getent group docker"));
    }

    #[tokio::test]
    async fn docker_group_present_usermod_succeeds() {
        // getent succeeds, usermod succeeds
        let exec = ScriptedRemoteExecutor::new([ok_result(), ok_result()]);

        let result = ensure_docker_group_membership(&exec, "uptrakit", false).await;

        assert!(result.is_ok());
        let calls = exec.recorded_calls();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].contains("getent group docker"));
        assert!(calls[1].contains("usermod -aG docker"));
        assert!(calls[1].contains("uptrakit"));
        // non-privileged: no sudo prefix
        assert!(!calls[1].starts_with("sudo "));
    }

    #[tokio::test]
    async fn docker_group_present_usermod_succeeds_privileged() {
        // getent succeeds, sudo usermod succeeds
        let exec = ScriptedRemoteExecutor::new([ok_result(), ok_result()]);

        let result = ensure_docker_group_membership(&exec, "uptrakit", true).await;

        assert!(result.is_ok());
        let calls = exec.recorded_calls();
        assert_eq!(calls.len(), 2);
        assert!(
            calls[1].starts_with("sudo "),
            "expected sudo prefix: {}",
            calls[1]
        );
        assert!(calls[1].contains("usermod -aG docker"));
    }

    #[tokio::test]
    async fn docker_group_present_usermod_fails_returns_ok() {
        // getent succeeds, usermod fails — must still return Ok (warn-only)
        let exec = ScriptedRemoteExecutor::new([
            ok_result(),
            err_result("usermod: group 'docker' does not exist"),
        ]);

        let result = ensure_docker_group_membership(&exec, "uptrakit", false).await;

        assert!(result.is_ok(), "usermod failure must be non-fatal");
        let calls = exec.recorded_calls();
        assert_eq!(calls.len(), 2);
    }
}
