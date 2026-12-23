//! Command execution utilities for plugin operations.
//!
//! Re-exports the [`CommandExecutor`] abstraction from `uptrakit_command` so
//! that plugin crates access everything through `uptrakit_plugin_infrastructure_core`.
//!
//! # Shared helper
//!
//! [`execute_and_capture`] is the canonical way for package-manager plugins to run
//! a subprocess and obtain its stdout as a `String`.  It handles the repetitive
//! `map_err` / `warn!` / `PluginError` conversion that previously appeared at every
//! call site.

use rootcause::prelude::*;

use crate::error::PluginError;

// Direct re-exports (no error conversion needed)
pub use uptrakit_command::{send_output, shell_escape};

// Executor abstraction re-exports
pub use uptrakit_command::{
    CommandExecutor, CommandMode, CommandOutput, CommandSpec, LocalCommandExecutor, StdioTunnel,
};

// Error conversion: CommandError -> PluginError
uptrakit_shared_macros::impl_report_conversion!(
    uptrakit_command::CommandError => PluginError, |e| {
        match e {
            uptrakit_command::CommandError::CommandSpawn(io) => PluginError::CommandSpawn(io),
            uptrakit_command::CommandError::CaptureFailed(s) => PluginError::CaptureFailed(s),
            uptrakit_command::CommandError::CommandFailed(code) => PluginError::CommandFailed(code),
            uptrakit_command::CommandError::CommandWait(io) => PluginError::CommandWait(io),
            uptrakit_command::CommandError::TimedOut => PluginError::TimedOut,
            uptrakit_command::CommandError::UnsupportedShell(s) => PluginError::UnsupportedShell(s),
            uptrakit_command::CommandError::UnsupportedOperation(s) => PluginError::UnsupportedOperation(s),
            uptrakit_command::CommandError::PtyAllocationFailed(io) => PluginError::CommandSpawn(io),
            uptrakit_command::CommandError::KilledBySignal(signal) => {
                PluginError::KilledBySignal(signal)
            }
            uptrakit_command::CommandError::TimedOutUnkillable => PluginError::TimedOutUnkillable,
            // CommandError is #[non_exhaustive]: variants added later in
            // uptrakit-command degrade to a generic internal error here
            // instead of breaking this cross-crate build.
            other => {
                tracing::warn!(error = %other, "unmapped command error variant; reporting it as an internal plugin error");
                PluginError::PluginInternal(other.to_string())
            }
        }
    }
);

/// Map a failed [`CommandExecutor`] call to the [`PluginError`] a plugin returns.
///
/// An unkillable command stays [`PluginError::TimedOutUnkillable`], so a retry
/// loop stops at it: a second run would stack on a process that may still hold
/// a lock. Every other error becomes a [`PluginError::PluginInternal`] that
/// holds `context` and the error message.
///
/// `context` says what failed, for example `"pacman -Q failed"`.
pub fn command_error(
    context: &str,
    error: Report<uptrakit_command::CommandError>,
) -> Report<PluginError> {
    if matches!(
        error.current_context(),
        uptrakit_command::CommandError::TimedOutUnkillable
    ) {
        return error
            .context_to::<PluginError>()
            .attach(context.to_string());
    }
    report!(PluginError::PluginInternal(format!("{context}: {error}")))
}

/// Result of a detection command for one item, or `Ok(None)` when the item is
/// absent.
///
/// Use this only for a query that exits 1 when the item is not found. Exit code
/// 1 and a missing program both mean that the software is absent.
///
/// # Errors
/// Every other error says nothing about the software: see
/// [`output_unless_missing`].
pub fn output_unless_absent(
    context: &str,
    result: uptrakit_command::Result<uptrakit_command::CommandOutput>,
) -> crate::Result<Option<uptrakit_command::CommandOutput>> {
    match result {
        Err(error)
            if matches!(
                error.current_context(),
                uptrakit_command::CommandError::CommandFailed(1)
            ) =>
        {
            Ok(None)
        }
        other => output_unless_missing(context, other),
    }
}

/// Result of a detection command, or `Ok(None)` when its program is missing.
/// Over SSH, the remote shell reports a missing program as exit code 127.
///
/// # Errors
/// Every other error says nothing about the software: another exit code, a
/// deadline, a signal death or a lost connection. It is returned through
/// [`command_error`] with `context`.
pub fn output_unless_missing(
    context: &str,
    result: uptrakit_command::Result<uptrakit_command::CommandOutput>,
) -> crate::Result<Option<uptrakit_command::CommandOutput>> {
    match result {
        Ok(output) => Ok(Some(output)),
        Err(error) => match error.current_context() {
            uptrakit_command::CommandError::CommandFailed(127) => Ok(None),
            uptrakit_command::CommandError::CommandSpawn(io)
                if io.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(None)
            }
            _ => Err(command_error(context, error)),
        },
    }
}

/// The most stderr lines that [`execute_with_stderr`] keeps.
const MAX_STDERR_LINES: usize = 64;

/// Run a command and also return its stderr lines, when it fails too.
///
/// A [`CommandError::CommandFailed`] holds only the exit code. Use this where
/// one exit code has two meanings and the message tells them apart, for example
/// a refused `sudo -n` and a command that itself exits 1. Lines after the first
/// [`MAX_STDERR_LINES`] are dropped.
///
/// [`CommandError::CommandFailed`]: uptrakit_command::CommandError::CommandFailed
pub async fn execute_with_stderr(
    executor: &dyn CommandExecutor,
    spec: &CommandSpec,
) -> (uptrakit_command::Result<CommandOutput>, Vec<String>) {
    let (output_tx, mut output_rx) = tokio::sync::mpsc::channel(MAX_STDERR_LINES);
    let mut stderr = Vec::new();
    let mut keep = |line: uptrakit_command::UpdateOutputLine| {
        if line.stream == uptrakit_shared_types::OutputStreamType::Stderr
            && stderr.len() < MAX_STDERR_LINES
        {
            stderr.push(line.text.trim_end().to_owned());
        }
    };
    let run = executor.execute(spec, &output_tx);
    tokio::pin!(run);
    // Read while the command runs: a full channel would stop its output.
    let result = loop {
        tokio::select! {
            result = &mut run => break result,
            Some(line) = output_rx.recv() => keep(line),
        }
    };
    while let Ok(line) = output_rx.try_recv() {
        keep(line);
    }
    (result, stderr)
}

/// Execute a command quietly and capture its stdout as a [`String`].
///
/// This is the canonical helper for package-manager plugins that need to run a
/// subprocess and inspect its output.  It encapsulates the repetitive
/// `execute_quiet` → `map_err` → `warn!` → `PluginError` pattern that would
/// otherwise appear at every call site.
///
/// # Behaviour
///
/// 1. Calls [`CommandExecutor::execute_quiet`] with `cmd`.
/// 2. On a process-level error (spawn failure, I/O error, timeout, …), logs a
///    warning and propagates a [`PluginError::PluginInternal`] that includes
///    `context` and the underlying error message. A command that could not be
///    killed propagates [`PluginError::TimedOutUnkillable`] instead (see
///    [`command_error`]).
/// 3. On a non-zero exit code, propagates [`PluginError::CommandFailed`] with
///    that exit code.
/// 4. On success (`exit_code == 0`) returns the captured stdout as a `String`.
///
/// # Parameters
///
/// * `executor` – the [`CommandExecutor`] to drive.
/// * `cmd` – the [`CommandSpec`] describing the subprocess.
/// * `context` – a short human-readable label used in log messages and error
///   strings (e.g. `"dpkg-query"`, `"apt-cache madison"`).
///
/// # Errors
///
/// Returns `Err` wrapped in [`rootcause::Report`] for any of the failure cases
/// described above.
///
/// # Examples
///
/// ```ignore
/// use uptrakit_plugin_infrastructure_core::command::{execute_and_capture, CommandSpec};
///
/// let output = execute_and_capture(
///     executor.as_ref(),
///     CommandSpec::exec("dpkg-query", ["--show", "--showformat=${Version}\\n", "nginx"]),
///     "dpkg-query",
/// )
/// .await?;
/// ```
pub async fn execute_and_capture(
    executor: &dyn CommandExecutor,
    cmd: CommandSpec,
    context: &str,
) -> crate::error::Result<String> {
    let cmd_output = executor.execute_quiet(&cmd).await.map_err(|e| {
        tracing::warn!(context, error = ?e, "command failed");
        command_error(&format!("{context} failed"), e)
    })?;

    if cmd_output.exit_code != 0 {
        tracing::warn!(
            context,
            exit_code = cmd_output.exit_code,
            "command exited with non-zero status"
        );
        bail!(PluginError::CommandFailed(cmd_output.exit_code));
    }

    Ok(cmd_output.output)
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;

    use super::*;

    /// The command writes more lines than the channel holds, so the call ends
    /// only when the lines are read while the command runs.
    #[tokio::test]
    async fn execute_with_stderr_keeps_the_first_stderr_lines_of_a_failed_command() {
        let script =
            "i=0; while [ $i -lt 200 ]; do echo out$i; echo err$i >&2; i=$((i+1)); done; exit 1";
        let spec = CommandSpec::exec("sh", ["-c", script].map(String::from));
        let (result, stderr) = execute_with_stderr(&LocalCommandExecutor, &spec).await;
        assert!(matches!(
            result.expect_err("exit 1").current_context(),
            uptrakit_command::CommandError::CommandFailed(1)
        ));
        let expected: Vec<String> = (0..MAX_STDERR_LINES).map(|i| format!("err{i}")).collect();
        assert_eq!(stderr, expected);
    }

    #[test]
    fn killed_by_signal_maps_with_number() {
        let converted = rootcause::report!(uptrakit_command::CommandError::KilledBySignal(9))
            .context_to::<PluginError>();
        assert!(matches!(
            converted.current_context(),
            PluginError::KilledBySignal(9)
        ));
    }

    #[test]
    fn timed_out_unkillable_maps_and_is_not_retryable() {
        let converted = rootcause::report!(uptrakit_command::CommandError::TimedOutUnkillable)
            .context_to::<PluginError>();
        assert!(matches!(
            converted.current_context(),
            PluginError::TimedOutUnkillable
        ));
        assert!(!converted.current_context().is_retryable());
        assert!(PluginError::KilledBySignal(9).is_retryable());
    }

    #[test]
    fn command_error_keeps_an_unkillable_command_typed() {
        let error = command_error(
            "dpkg-query failed",
            report!(uptrakit_command::CommandError::TimedOutUnkillable),
        );
        assert!(matches!(
            error.current_context(),
            PluginError::TimedOutUnkillable
        ));
        assert!(error.to_string().contains("dpkg-query failed"), "{error}");
    }

    #[test]
    fn command_error_wraps_other_errors_with_the_context() {
        let error = command_error(
            "dpkg-query failed",
            report!(uptrakit_command::CommandError::TimedOut),
        );
        assert!(
            matches!(
                error.current_context(),
                PluginError::PluginInternal(message) if message.starts_with("dpkg-query failed: ")
            ),
            "{error}"
        );
    }

    /// Minimal inline executor for unit tests in this module.
    ///
    /// `execute_quiet` returns `Ok(CommandOutput { output, exit_code })` for
    /// exit_code 0 and `Err(CommandError::CommandFailed(code))` for non-zero
    /// codes — matching the contract that [`execute_and_capture`] must handle.
    struct StubExecutor {
        output: &'static str,
        exit_code: i32,
    }

    #[async_trait]
    impl CommandExecutor for StubExecutor {
        async fn execute(
            &self,
            _spec: &CommandSpec,
            _output_tx: &tokio::sync::mpsc::Sender<crate::UpdateOutputLine>,
        ) -> uptrakit_command::Result<CommandOutput> {
            Ok(CommandOutput {
                output: self.output.to_string(),
                exit_code: self.exit_code,
            })
        }

        async fn execute_quiet(
            &self,
            _spec: &CommandSpec,
        ) -> uptrakit_command::Result<CommandOutput> {
            Ok(CommandOutput {
                output: self.output.to_string(),
                exit_code: self.exit_code,
            })
        }
    }

    // ── execute_and_capture ────────────────────────────────────────────────────

    #[tokio::test]
    async fn execute_and_capture_success_returns_stdout() {
        let executor = StubExecutor {
            output: "hello world\n",
            exit_code: 0,
        };
        let result = execute_and_capture(
            &executor,
            CommandSpec::exec("echo", ["hello world".to_string()]),
            "echo",
        )
        .await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "hello world\n");
    }

    #[tokio::test]
    async fn execute_and_capture_nonzero_exit_propagates_command_failed() {
        let executor = StubExecutor {
            output: "",
            exit_code: 2,
        };
        let err = execute_and_capture(
            &executor,
            CommandSpec::exec("false", [] as [String; 0]),
            "false",
        )
        .await
        .unwrap_err();
        let kind = err.current_context();
        assert!(matches!(kind, PluginError::CommandFailed(2)));
    }

    #[tokio::test]
    async fn execute_and_capture_process_error_propagates_plugin_internal() {
        /// Executor that always returns a process-level spawn error.
        struct AlwaysFailExecutor;

        #[async_trait]
        impl CommandExecutor for AlwaysFailExecutor {
            async fn execute(
                &self,
                _spec: &CommandSpec,
                _output_tx: &tokio::sync::mpsc::Sender<crate::UpdateOutputLine>,
            ) -> uptrakit_command::Result<CommandOutput> {
                bail!(uptrakit_command::CommandError::CommandSpawn(
                    std::io::Error::new(std::io::ErrorKind::NotFound, "not found")
                ))
            }

            async fn execute_quiet(
                &self,
                _spec: &CommandSpec,
            ) -> uptrakit_command::Result<CommandOutput> {
                bail!(uptrakit_command::CommandError::CommandSpawn(
                    std::io::Error::new(std::io::ErrorKind::NotFound, "not found")
                ))
            }
        }

        let err = execute_and_capture(
            &AlwaysFailExecutor,
            CommandSpec::exec("missing-binary", [] as [String; 0]),
            "missing-binary",
        )
        .await
        .unwrap_err();
        let kind = err.current_context();
        assert!(matches!(kind, PluginError::PluginInternal(_)));
    }
}
