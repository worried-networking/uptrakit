//! SSH-backed [`CommandExecutor`] implementations.
//!
//! [`SshCommandExecutor`] is the raw, protocol-agnostic base: it wraps an
//! [`SshSession`] and exposes `exec_raw` + a session accessor with no
//! assumptions about the remote shell.
//!
//! [`PosixSshCommandExecutor`] wraps the base and implements
//! [`CommandExecutor`] with POSIX command-string building.  This is the
//! implementation used for all existing Linux/macOS SSH hosts.
//!
//! A future `RouterOsSshExecutor` will wrap [`SshCommandExecutor`] with
//! RouterOS-specific command encoding instead.

use std::sync::Arc;

use async_trait::async_trait;
use rootcause::prelude::*;
use tokio::sync::mpsc;
use uptrakit_command::{
    CommandError, CommandExecutor, CommandOutput, CommandSpec, DEFAULT_COMMAND_TIMEOUT,
    StdioTunnel, UpdateOutputLine,
};

use crate::error::Error;
use crate::ssh_stdio_tunnel::SshStdioTunnel;
use crate::ssh_transport::{RemoteCommandResult, SshExecError, SshSession, StreamingOutcome};

// ── Raw base ──────────────────────────────────────────────────────────

/// Raw SSH exec channel with no POSIX assumptions.
///
/// Used as the foundation for both [`PosixSshCommandExecutor`] and the
/// upcoming `RouterOsSshExecutor`.
pub(crate) struct SshCommandExecutor {
    session: Arc<SshSession>,
}

impl SshCommandExecutor {
    /// Create a new raw executor backed by the given SSH session.
    pub(crate) fn new(session: Arc<SshSession>) -> Self {
        Self { session }
    }

    /// Execute a raw command string on the remote host.
    ///
    /// Returns combined stdout + stderr. `timeout: None` applies the default
    /// deadline ([`uptrakit_command::DEFAULT_COMMAND_TIMEOUT`]); it does not
    /// mean unbounded.
    pub(crate) async fn exec_raw(
        &self,
        cmd: &str,
        timeout: Option<std::time::Duration>,
    ) -> std::result::Result<String, SshExecError> {
        self.session.exec_raw(cmd, timeout).await
    }

    /// Access the underlying [`SshSession`].
    ///
    /// Used by RouterOS bootstrap helpers that need the full
    /// [`uptrakit_command::RemoteCommandResult`] (with `exit_code` and split
    /// stdout/stderr) — `exec_raw` collapses both, which is unsafe for
    /// destructive ROS commands where errors land in stdout/stderr while exit
    /// code remains 0.
    pub(crate) fn session(&self) -> &Arc<SshSession> {
        &self.session
    }

    /// Upload `data` to `remote_path` via SFTP.
    pub(crate) async fn sftp_put(
        &self,
        remote_path: &str,
        data: &[u8],
    ) -> std::result::Result<(), crate::ssh_transport::SshExecError> {
        self.session.sftp_put(remote_path, data).await
    }

    /// Delete `remote_path` via SFTP.
    pub(crate) async fn sftp_remove(
        &self,
        remote_path: &str,
    ) -> std::result::Result<(), crate::ssh_transport::SshExecError> {
        self.session.sftp_remove(remote_path).await
    }
}

// ── POSIX wrapper ─────────────────────────────────────────────────────

/// Executes POSIX commands on a remote host via SSH.
///
/// Wraps [`SshCommandExecutor`] and implements [`CommandExecutor`] by building
/// POSIX-safe command strings with `build_remote_command_string`.
pub(crate) struct PosixSshCommandExecutor {
    inner: SshCommandExecutor,
}

impl PosixSshCommandExecutor {
    /// Create a new POSIX executor backed by the given SSH session.
    pub(crate) fn new(session: Arc<SshSession>) -> Self {
        Self {
            inner: SshCommandExecutor::new(session),
        }
    }

    /// Shared implementation for `execute` and `execute_quiet`.
    ///
    /// When `output_tx` is `Some`, streamed output is forwarded to the channel.
    /// When `log_failures` is `true`, non-zero exit codes produce a WARN log
    /// with stderr/stdout context (used for the non-quiet path).
    async fn run_remote(
        &self,
        spec: &CommandSpec,
        output_tx: Option<&mpsc::Sender<UpdateOutputLine>>,
        log_failures: bool,
    ) -> uptrakit_command::Result<CommandOutput> {
        let remote_cmd = build_remote_command_string(spec)?;
        tracing::debug!(cmd_len = remote_cmd.len(), "executing remote SSH command");

        let resolved = spec.timeout.unwrap_or(DEFAULT_COMMAND_TIMEOUT);

        let fut = self.inner.session.exec_command_streaming_outcome(
            &remote_cmd,
            output_tx,
            Some(resolved),
        );

        let result = match fut.await {
            Ok(outcome) => outcome_into_result(outcome)?,
            Err(e) if matches!(e.current_context(), Error::SshCommandTimedOut(_)) => {
                return Err(report!(CommandError::TimedOut));
            }
            Err(e) => {
                return Err(report!(CommandError::CommandSpawn(std::io::Error::other(
                    e.to_string()
                ))));
            }
        };

        if result.exit_code != 0 {
            let exit_code = i32::try_from(result.exit_code).unwrap_or(-1);
            if log_failures {
                log_failed_command_output(exit_code, &result.stderr, &result.stdout);
            }
            bail!(CommandError::CommandFailed(exit_code));
        }

        let mut output = result.stdout;
        output.push_str(&result.stderr);

        let exit_code = i32::try_from(result.exit_code).unwrap_or(0);
        Ok(CommandOutput { output, exit_code })
    }
}

#[async_trait]
impl CommandExecutor for PosixSshCommandExecutor {
    async fn execute(
        &self,
        spec: &CommandSpec,
        output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> uptrakit_command::Result<CommandOutput> {
        self.run_remote(spec, Some(output_tx), true).await
    }

    async fn execute_quiet(&self, spec: &CommandSpec) -> uptrakit_command::Result<CommandOutput> {
        self.run_remote(spec, None, false).await
    }

    fn supports_stdio_tunnel(&self) -> bool {
        true
    }

    #[cfg(feature = "interactive")]
    fn supports_interactive(&self) -> bool {
        true
    }

    #[cfg(feature = "interactive")]
    async fn execute_interactive(
        &self,
        spec: &CommandSpec,
        output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> uptrakit_command::Result<uptrakit_command::executor::InteractiveHandle> {
        let remote_cmd = build_remote_command_string(spec)?;
        tracing::debug!(
            cmd_len = remote_cmd.len(),
            "executing interactive remote SSH command"
        );
        self.inner
            .session
            .exec_command_interactive(&remote_cmd, output_tx, spec.timeout)
            .await
            .map_err(|e| {
                report!(CommandError::CommandSpawn(std::io::Error::other(
                    e.to_string()
                )))
            })
    }

    async fn open_stdio_tunnel(
        &self,
        command: &str,
    ) -> uptrakit_command::Result<Box<dyn StdioTunnel>> {
        tracing::debug!("opening SSH stdio tunnel");
        let channel = self
            .inner
            .session
            .open_channel_for_command(command)
            .await
            .map_err(|e| {
                report!(CommandError::CommandSpawn(std::io::Error::other(
                    e.to_string()
                )))
            })?;
        Ok(Box::new(SshStdioTunnel::new(channel)))
    }
}

// ── Shared helpers ────────────────────────────────────────────────────

/// Log stderr (and stdout if stderr is empty) from a failed remote command.
///
/// When a remote command fails, the exit code alone is rarely enough to
/// diagnose the problem. This helper emits a WARN-level log with the
/// command's stderr output so that failures like "command not found",
/// "permission denied", or "No such file" are immediately visible in the
/// agent logs without having to cross-reference streamed output on the
/// controller.
fn log_failed_command_output(exit_code: i32, stderr: &str, stdout: &str) {
    let stderr = stderr.trim();
    let stdout = stdout.trim();
    if !stderr.is_empty() {
        tracing::warn!(exit_code, stderr = %stderr, "remote command failed");
    } else if !stdout.is_empty() {
        // Some programs (notably shell scripts) write errors to stdout.
        tracing::warn!(exit_code, stdout = %stdout, "remote command failed");
    }
}

/// A signal death with no exit status becomes `KilledBySignal`; anything else
/// passes its result through.
fn outcome_into_result(outcome: StreamingOutcome) -> uptrakit_command::Result<RemoteCommandResult> {
    if let Some(name) = outcome.killed_by_signal.as_deref() {
        bail!(CommandError::KilledBySignal(ssh_signal_number(name)));
    }
    Ok(outcome.result)
}

/// Map an SSH `exit-signal` name (RFC 4254 §6.10, no "SIG" prefix; here the
/// Debug text of `russh::Sig`) to the local signal number. `0` means "signal
/// unknown": names with no common mapping, and `Custom("…")` values.
fn ssh_signal_number(name: &str) -> i32 {
    match name {
        "HUP" => 1,
        "INT" => 2,
        "QUIT" => 3,
        "ILL" => 4,
        "ABRT" => 6,
        "FPE" => 8,
        "KILL" => 9,
        "SEGV" => 11,
        "PIPE" => 13,
        "ALRM" => 14,
        "TERM" => 15,
        _ => 0,
    }
}

/// Convert a [`CommandSpec`] to a single shell-safe command string
/// suitable for remote execution over SSH.
///
/// Delegates to [`uptrakit_command::build_remote_command_string`].
pub(crate) fn build_remote_command_string(spec: &CommandSpec) -> uptrakit_command::Result<String> {
    uptrakit_command::build_remote_command_string(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_signal_number_maps_bare_names_and_unknown_to_zero() {
        // POSIX/Linux signal numbers (identical on macOS for these), written
        // out independently of the function under test.
        let cases = [
            ("HUP", 1),
            ("INT", 2),
            ("QUIT", 3),
            ("ILL", 4),
            ("ABRT", 6),
            ("FPE", 8),
            ("KILL", 9),
            ("SEGV", 11),
            ("PIPE", 13),
            ("ALRM", 14),
            ("TERM", 15),
            (r#"Custom("FOO")"#, 0),
            ("", 0),
        ];
        for (name, expected) in cases {
            assert_eq!(ssh_signal_number(name), expected, "name={name:?}");
        }
    }

    #[test]
    fn outcome_into_result_maps_signal_death_to_killed_by_signal() {
        let outcome = StreamingOutcome {
            result: RemoteCommandResult {
                stdout: "o".to_owned(),
                stderr: "e".to_owned(),
                exit_code: u32::MAX,
            },
            killed_by_signal: Some("KILL".to_owned()),
        };
        let err = outcome_into_result(outcome).expect_err("signal death is an error");
        assert!(
            matches!(err.current_context(), CommandError::KilledBySignal(9)),
            "got {err}"
        );
    }

    #[test]
    fn outcome_into_result_passes_a_normal_result_through() {
        let outcome = StreamingOutcome {
            result: RemoteCommandResult {
                stdout: "out".to_owned(),
                stderr: "err".to_owned(),
                exit_code: 3,
            },
            killed_by_signal: None,
        };
        let result = outcome_into_result(outcome).expect("no signal is Ok");
        assert_eq!(result.exit_code, 3);
        assert_eq!(result.stdout, "out");
        assert_eq!(result.stderr, "err");
    }

    // ── build_remote_command_string tests ─────────────────────────────

    #[test]
    fn exec_simple_command() {
        let spec = CommandSpec::exec("echo", ["hello".to_string()]);
        let result = build_remote_command_string(&spec).expect("exec mode always succeeds");
        assert_eq!(result, "'echo' 'hello'");
    }

    #[test]
    fn exec_with_spaces_in_args() {
        let spec = CommandSpec::exec(
            "docker",
            ["pull".to_string(), "my image:latest".to_string()],
        );
        let result = build_remote_command_string(&spec).expect("exec mode always succeeds");
        assert_eq!(result, "'docker' 'pull' 'my image:latest'");
    }

    #[test]
    fn exec_with_quotes_in_args() {
        let spec = CommandSpec::exec("echo", ["it's a test".to_string()]);
        let result = build_remote_command_string(&spec).expect("exec mode always succeeds");
        assert_eq!(result, "'echo' 'it'\\''s a test'");
    }

    #[test]
    fn exec_no_args() {
        let spec = CommandSpec::exec("whoami", Vec::<String>::new());
        let result = build_remote_command_string(&spec).expect("exec mode always succeeds");
        assert_eq!(result, "'whoami'");
    }

    #[test]
    fn shell_mode_wraps_with_fail_early() {
        let spec = CommandSpec::shell("echo hello && echo world");
        let result = build_remote_command_string(&spec).expect("bash is a supported shell");
        // Shell mode resolves to: ("bash", ["-c", "set -euo pipefail\n..."])
        assert!(result.starts_with("'bash' '-c'"));
        assert!(result.contains("set -euo pipefail"));
        assert!(result.contains("echo hello && echo world"));
    }

    #[test]
    fn with_working_dir() {
        let spec = CommandSpec::exec("ls", ["-la".to_string()]).with_working_dir("/opt/my app");
        let result = build_remote_command_string(&spec).expect("exec mode always succeeds");
        assert_eq!(result, "cd '/opt/my app' && 'ls' '-la'");
    }

    #[test]
    fn shell_injection_prevention() {
        let spec = CommandSpec::exec(
            "echo",
            [
                "$(whoami)".to_string(),
                "; rm -rf /".to_string(),
                "`id`".to_string(),
            ],
        );
        let result = build_remote_command_string(&spec).expect("exec mode always succeeds");
        // All special characters are safely wrapped in single quotes.
        assert_eq!(result, "'echo' '$(whoami)' '; rm -rf /' '`id`'");
    }

    #[test]
    fn working_dir_with_special_chars() {
        let spec = CommandSpec::exec("ls", Vec::<String>::new())
            .with_working_dir("/opt/dir with spaces; rm -rf /");
        let result = build_remote_command_string(&spec).expect("exec mode always succeeds");
        assert!(result.starts_with("cd '/opt/dir with spaces; rm -rf /'"));
    }

    #[test]
    fn env_vars_prepended_to_command() {
        let spec = CommandSpec::exec("apt-get", ["install".to_string()])
            .with_env("DEBIAN_FRONTEND", "noninteractive");
        let result = build_remote_command_string(&spec).expect("exec mode always succeeds");
        assert_eq!(
            result,
            "DEBIAN_FRONTEND='noninteractive' 'apt-get' 'install'"
        );
    }

    #[test]
    fn multiple_env_vars_prepended_in_order() {
        let spec = CommandSpec::exec("env_test", Vec::<String>::new())
            .with_env("FOO", "bar")
            .with_env("BAZ", "qux");
        let result = build_remote_command_string(&spec).expect("exec mode always succeeds");
        assert_eq!(result, "FOO='bar' BAZ='qux' 'env_test'");
    }

    #[test]
    fn env_var_value_with_special_chars_is_escaped() {
        let spec = CommandSpec::exec("echo", Vec::<String>::new()).with_env("MSG", "it's fine");
        let result = build_remote_command_string(&spec).expect("exec mode always succeeds");
        assert_eq!(result, "MSG='it'\\''s fine' 'echo'");
    }
}
