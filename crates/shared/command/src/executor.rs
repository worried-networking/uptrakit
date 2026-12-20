//! Command execution abstraction.
//!
//! Defines [`CommandExecutor`] for decoupling command preparation from execution,
//! and [`LocalCommandExecutor`] for running commands on the local machine.

use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::command::run_command_exec_impl;
use crate::error::CommandError;
use rootcause::prelude::*;

use crate::types::{DEFAULT_COMMAND_TIMEOUT, UpdateOutputLine};

// Re-export types that were previously defined here, so that existing
// `use crate::executor::{CommandOutput, CommandSpec, …}` paths keep working.
#[cfg(feature = "interactive")]
pub use crate::types::InteractiveHandle;
pub use crate::types::{CommandMode, CommandOutput, CommandSpec};

/// A bidirectional byte stream connected to a remote command's stdin/stdout.
///
/// Implementations wrap transport-specific channel types (e.g. russh
/// `ChannelStream`) and expose them as a unified `AsyncRead + AsyncWrite`
/// interface. The Docker plugin uses this to run `docker system dial-stdio`
/// over an SSH channel without spawning a second SSH connection.
pub trait StdioTunnel: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}

/// Trait for executing commands.
///
/// Plugins call methods on this trait instead of spawning processes directly.
/// The default implementation ([`LocalCommandExecutor`]) runs commands on the
/// local machine; future implementations (e.g., SSH) can run them remotely.
///
/// # Writing a decorator
///
/// A decorator wraps an inner executor, for example
/// [`crate::SudoAwareCommandExecutor`]. It must override **every** method
/// that has a default body and forward it to the inner executor, also the
/// methods it does not change: `supports_stdio_tunnel`, `open_stdio_tunnel`
/// and, under the `interactive` feature, `supports_interactive` and
/// `execute_interactive`. A method that is not overridden falls back to the
/// default (`false` or `UnsupportedOperation`) and silently hides the inner
/// executor's capability.
///
/// The tests of every decorator call `test_support::forwarding_gaps`
/// (feature `test-support`) and assert an empty result. When you add a
/// defaulted method to this trait, add a `ForwardingGap` variant and a check
/// for it in `forwarding_gaps`, and forward the method in every decorator.
#[async_trait]
pub trait CommandExecutor: Send + Sync {
    /// Execute a command, streaming output through `output_tx`.
    ///
    /// Returns the accumulated output and exit code on success.
    async fn execute(
        &self,
        spec: &CommandSpec,
        output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> crate::Result<CommandOutput>;

    /// Execute a command without streaming output.
    ///
    /// Output is still accumulated and returned.
    async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput>;

    /// Whether this executor supports opening stdio tunnels.
    ///
    /// When `true`, [`open_stdio_tunnel`](Self::open_stdio_tunnel) can be
    /// called to obtain a bidirectional byte stream connected to a remote
    /// command's stdin/stdout. The default implementation returns `false`.
    fn supports_stdio_tunnel(&self) -> bool {
        false
    }

    /// Open a bidirectional stdio tunnel to the given command.
    ///
    /// The returned [`StdioTunnel`] connects the caller's reads/writes to the
    /// remote command's stdout/stdin respectively. This is used by the Docker
    /// plugin to run `docker system dial-stdio` over an existing SSH session
    /// without spawning a second SSH connection.
    ///
    /// The default implementation returns
    /// [`CommandError::UnsupportedOperation`].
    async fn open_stdio_tunnel(&self, _command: &str) -> crate::Result<Box<dyn StdioTunnel>> {
        bail!(CommandError::UnsupportedOperation(
            "stdio tunnel not supported by this executor".into()
        ))
    }

    /// Whether this executor supports interactive (PTY-backed) execution.
    ///
    /// When `true`, [`execute_interactive`](Self::execute_interactive) can be
    /// called to run a command with a real terminal, stdin forwarding, and
    /// signal delivery. The default implementation returns `false`.
    #[cfg(feature = "interactive")]
    fn supports_interactive(&self) -> bool {
        false
    }

    /// Execute a command interactively with PTY allocation.
    ///
    /// The returned [`InteractiveHandle`] provides channels for stdin/signal
    /// forwarding and a completion future. Output is streamed via `output_tx`.
    ///
    /// The default implementation returns [`CommandError::UnsupportedOperation`].
    #[cfg(feature = "interactive")]
    async fn execute_interactive(
        &self,
        _spec: &CommandSpec,
        _output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> crate::Result<InteractiveHandle> {
        bail!(CommandError::UnsupportedOperation(
            "interactive execution not supported by this executor".into()
        ))
    }
}

/// Remote `timeout(1)` wrapper parameters for
/// [`build_remote_command_string_wrapped`].
///
/// `timeout_path` is the absolute path pinned by the per-session behavioural
/// probe in the SSH agent — never a bare `timeout`, so PATH games on the
/// remote cannot swap the binary between probe and use.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTimeoutWrapper {
    /// Absolute path to the probed `timeout` binary.
    pub timeout_path: String,
    /// Budget handed to `timeout` as its duration argument.
    pub budget: std::time::Duration,
}

impl RemoteTimeoutWrapper {
    /// A wrapper for the probed `timeout` at `timeout_path` with `budget`.
    #[must_use]
    pub fn new(timeout_path: String, budget: std::time::Duration) -> Self {
        Self {
            timeout_path,
            budget,
        }
    }
}

/// Whole seconds for `timeout`'s duration argument: rounded up, minimum 1.
/// GNU `timeout` treats `0` as "no timeout", so `0` is never rendered.
fn wrapper_budget_secs(budget: std::time::Duration) -> u64 {
    // saturating_add: Duration::MAX must not overflow (panic = "abort").
    budget
        .as_secs()
        .saturating_add(u64::from(budget.subsec_nanos() > 0))
        .max(1)
}

/// Convert a [`CommandSpec`] to a single shell-safe command string
/// suitable for remote execution.
///
/// Uses `spec.resolve()` to obtain `(program, args)` for both Exec and
/// Shell modes, then shell-escapes each component. When `working_dir`
/// is set, prepends `cd '<dir>' &&`.
///
/// Returns [`CommandError::UnsupportedShell`] if the shell variant is
/// not recognized.
pub fn build_remote_command_string(spec: &CommandSpec) -> crate::Result<String> {
    build_remote_command_string_wrapped(spec, None)
}

/// Like [`build_remote_command_string`], optionally prefixing the program
/// with a remote-side deadline: `timeout -k <KILL_GRACE> <budget>` slots
/// between the env assignments and the program, keeping `cd` outside.
///
/// Caller contract: never pass a wrapper for privileged/sudo commands —
/// sudoers `TIMEOUT=` (not this wrapper) bounds the root side, and wrapping
/// `sudo` would only kill the unprivileged sudo front-end.
///
/// # Errors
/// The same errors as [`build_remote_command_string`]: a spec that cannot
/// be rendered as a remote shell command string.
pub fn build_remote_command_string_wrapped(
    spec: &CommandSpec,
    wrapper: Option<&RemoteTimeoutWrapper>,
) -> crate::Result<String> {
    let (program, args) = spec.resolve()?;

    let mut parts = Vec::with_capacity(spec.envs.len() + 5 + args.len());
    for (name, value) in &spec.envs {
        parts.push(format!("{name}={}", crate::shell_escape(value)));
    }
    if let Some(w) = wrapper {
        parts.push(crate::shell_escape(&w.timeout_path));
        parts.push("-k".to_string());
        parts.push(crate::signals::KILL_GRACE.as_secs().to_string());
        parts.push(wrapper_budget_secs(w.budget).to_string());
    }
    parts.push(crate::shell_escape(&program));
    for arg in &args {
        parts.push(crate::shell_escape(arg));
    }

    let command_str = parts.join(" ");

    Ok(match &spec.working_dir {
        Some(dir) => format!("cd {} && {}", crate::shell_escape(dir), command_str),
        None => command_str,
    })
}

/// A [`CommandExecutor`] that returns an error on use.
///
/// The controller process never executes local commands directly for
/// API-based plugins (GitHub, Docker, npm registry). This struct satisfies
/// the `Arc<dyn CommandExecutor>` requirement of plugin construction without
/// pulling in a real executor.
///
/// Calling either method is a bug in the calling code; it returns
/// [`CommandError::UnsupportedOperation`] with a diagnostic message instead
/// of panicking.
pub struct NoopCommandExecutor;

#[async_trait]
impl CommandExecutor for NoopCommandExecutor {
    async fn execute(
        &self,
        _spec: &CommandSpec,
        _output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> crate::Result<CommandOutput> {
        bail!(CommandError::UnsupportedOperation(
            "NoopCommandExecutor::execute called on the controller — this is a bug".into()
        ))
    }

    async fn execute_quiet(&self, _spec: &CommandSpec) -> crate::Result<CommandOutput> {
        bail!(CommandError::UnsupportedOperation(
            "NoopCommandExecutor::execute_quiet called on the controller — this is a bug".into()
        ))
    }
}

/// Executes commands on the local machine via `tokio::process::Command`.
pub struct LocalCommandExecutor;

#[async_trait]
impl CommandExecutor for LocalCommandExecutor {
    async fn execute(
        &self,
        spec: &CommandSpec,
        output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> crate::Result<CommandOutput> {
        let timeout = spec.timeout.unwrap_or(DEFAULT_COMMAND_TIMEOUT);
        tracing::debug!(timeout = ?timeout, "executing command");
        let (program, args) = spec.resolve()?;
        let (output, exit_code) = run_command_exec_impl(
            &program,
            &args,
            spec.working_dir.as_deref(),
            &spec.envs,
            Some(output_tx),
            timeout,
            spec.abandonment,
        )
        .await?;
        tracing::debug!(exit_code, "command completed");
        Ok(CommandOutput { output, exit_code })
    }

    async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput> {
        let timeout = spec.timeout.unwrap_or(DEFAULT_COMMAND_TIMEOUT);
        tracing::debug!(timeout = ?timeout, "executing command (quiet)");
        let (program, args) = spec.resolve()?;
        let (output, exit_code) = run_command_exec_impl(
            &program,
            &args,
            spec.working_dir.as_deref(),
            &spec.envs,
            None,
            timeout,
            spec.abandonment,
        )
        .await?;
        tracing::debug!(exit_code, "command completed");
        Ok(CommandOutput { output, exit_code })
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
    ) -> crate::Result<InteractiveHandle> {
        crate::interactive::run_interactive(spec, output_tx).await
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "test assertions — is_ok/is_err checks are idiomatic in tests"
    )]
    use super::*;
    use std::time::Duration;
    use uptrakit_shared_types::HookShell;

    // ── remote timeout wrapper goldens ─────────────────────────────────

    fn wrapper() -> RemoteTimeoutWrapper {
        RemoteTimeoutWrapper {
            timeout_path: "/usr/bin/timeout".to_string(),
            budget: Duration::from_secs(600),
        }
    }

    #[test]
    fn wrapped_plain_command_golden() {
        let spec = CommandSpec::exec("echo", vec!["hello world".to_string()]);
        let cmd = build_remote_command_string_wrapped(&spec, Some(&wrapper()))
            .expect("exec mode always succeeds");
        assert_eq!(
            cmd,
            format!(
                "'/usr/bin/timeout' -k {} 600 'echo' 'hello world'",
                crate::signals::KILL_GRACE.as_secs()
            )
        );
    }

    #[test]
    fn wrapped_env_command_places_wrapper_after_envs() {
        let spec =
            CommandSpec::exec("printenv", vec!["FOO".to_string()]).with_env("FOO", "bar baz");
        let cmd = build_remote_command_string_wrapped(&spec, Some(&wrapper()))
            .expect("exec mode always succeeds");
        assert_eq!(
            cmd,
            format!(
                "FOO='bar baz' '/usr/bin/timeout' -k {} 600 'printenv' 'FOO'",
                crate::signals::KILL_GRACE.as_secs()
            )
        );
    }

    #[test]
    fn wrapped_cwd_command_keeps_cd_prefix_outside_wrapper() {
        let mut spec = CommandSpec::exec("ls", Vec::<String>::new());
        spec.working_dir = Some("/opt/app data".to_string());
        let cmd = build_remote_command_string_wrapped(&spec, Some(&wrapper()))
            .expect("exec mode always succeeds");
        assert_eq!(
            cmd,
            format!(
                "cd '/opt/app data' && '/usr/bin/timeout' -k {} 600 'ls'",
                crate::signals::KILL_GRACE.as_secs()
            )
        );
    }

    #[test]
    fn wrapped_budget_rounds_up_and_never_renders_zero() {
        let spec = CommandSpec::exec("ls", Vec::<String>::new());
        for (budget_ms, rendered) in [(1500_u64, "2"), (300, "1"), (0, "1"), (600_000, "600")] {
            let w = RemoteTimeoutWrapper {
                timeout_path: "/usr/bin/timeout".to_string(),
                budget: Duration::from_millis(budget_ms),
            };
            let cmd = build_remote_command_string_wrapped(&spec, Some(&w)).expect("exec mode");
            assert_eq!(
                cmd,
                format!(
                    "'/usr/bin/timeout' -k {} {rendered} 'ls'",
                    crate::signals::KILL_GRACE.as_secs()
                ),
                "budget {budget_ms} ms"
            );
        }
        // Duration::MAX must saturate, not overflow.
        let w = RemoteTimeoutWrapper {
            timeout_path: "/usr/bin/timeout".to_string(),
            budget: Duration::MAX,
        };
        let cmd = build_remote_command_string_wrapped(&spec, Some(&w)).expect("exec mode");
        assert!(cmd.ends_with(&format!(" {} 'ls'", u64::MAX)));
    }

    #[test]
    fn unwrapped_matches_legacy_builder() {
        let mut spec = CommandSpec::exec("ls", vec!["-la".to_string()]).with_env("A", "b c");
        spec.working_dir = Some("/tmp".to_string());
        assert_eq!(
            build_remote_command_string_wrapped(&spec, None).expect("exec mode"),
            build_remote_command_string(&spec).expect("exec mode"),
        );
        assert_eq!(
            build_remote_command_string(&spec).expect("exec mode"),
            "cd '/tmp' && A='b c' 'ls' '-la'"
        );
    }

    // ── CommandSpec constructor tests ──────────────────────────────────

    #[test]
    fn exec_constructor() {
        let spec = CommandSpec::exec("echo", ["hello".to_string()]);
        assert!(matches!(&spec.mode, CommandMode::Exec { program, args }
            if program == "echo" && args == &["hello".to_string()]));
        assert!(spec.working_dir.is_none());
        assert!(spec.timeout.is_none());
        assert!(!spec.privileged);
        assert!(spec.envs.is_empty());
    }

    #[test]
    fn with_env_builder_single() {
        let spec = CommandSpec::exec("apt-get", Vec::<String>::new())
            .with_env("DEBIAN_FRONTEND", "noninteractive");
        assert_eq!(
            spec.envs,
            vec![("DEBIAN_FRONTEND".to_string(), "noninteractive".to_string())]
        );
    }

    #[test]
    fn with_env_builder_chained() {
        let spec = CommandSpec::exec("env", Vec::<String>::new())
            .with_env("FOO", "bar")
            .with_env("BAZ", "qux");
        assert_eq!(spec.envs.len(), 2);
        assert_eq!(spec.envs[0], ("FOO".to_string(), "bar".to_string()));
        assert_eq!(spec.envs[1], ("BAZ".to_string(), "qux".to_string()));
    }

    #[test]
    fn privileged_builder() {
        let spec = CommandSpec::exec("apt-get", Vec::<String>::new()).privileged();
        assert!(spec.privileged);
    }

    #[test]
    fn shell_constructor_not_privileged_by_default() {
        let spec = CommandSpec::shell("echo hello");
        assert!(!spec.privileged);
    }

    #[test]
    fn shell_constructor_defaults_to_bash() {
        let spec = CommandSpec::shell("echo hello");
        assert!(matches!(&spec.mode, CommandMode::Shell { command, shell }
            if command == "echo hello" && *shell == HookShell::Bash));
        assert!(spec.working_dir.is_none());
    }

    #[test]
    fn shell_with_specific_shell() {
        let spec = CommandSpec::shell_with("echo hello", HookShell::Sh);
        assert!(matches!(&spec.mode, CommandMode::Shell { command, shell }
            if command == "echo hello" && *shell == HookShell::Sh));
    }

    #[test]
    fn with_working_dir_builder() {
        let spec = CommandSpec::exec("ls", Vec::<String>::new()).with_working_dir("/tmp");
        assert_eq!(spec.working_dir.as_deref(), Some("/tmp"));
    }

    // ── CommandSpec::resolve tests ────────────────────────────────────

    #[test]
    fn resolve_exec_passthrough() {
        let spec = CommandSpec::exec("docker", ["pull".to_string(), "nginx".to_string()]);
        let (program, args) = spec.resolve().expect("exec mode always succeeds");
        assert_eq!(program, "docker");
        assert_eq!(args, vec!["pull", "nginx"]);
    }

    #[test]
    fn resolve_shell_wraps_with_fail_early() {
        let spec = CommandSpec::shell("echo hello");
        let (program, args) = spec.resolve().expect("bash is a supported shell");
        assert_eq!(program, "bash");
        assert_eq!(args.len(), 2);
        assert_eq!(args[0], "-c");
        assert!(args[1].starts_with("set -euo pipefail\n"));
        assert!(args[1].ends_with("echo hello"));
    }

    #[test]
    fn resolve_shell_sh() {
        let spec = CommandSpec::shell_with("echo hello", HookShell::Sh);
        let (program, args) = spec.resolve().expect("sh is a supported shell");
        assert_eq!(program, "sh");
        assert_eq!(args[0], "-c");
        assert!(args[1].starts_with("set -eu\n"));
    }

    // ── LocalCommandExecutor tests ────────────────────────────────────

    #[tokio::test]
    async fn execute_streams_output() {
        let executor = LocalCommandExecutor;
        let (tx, mut rx) = mpsc::channel(100);
        let spec = CommandSpec::shell("echo hello");
        let result = executor.execute(&spec, &tx).await;
        assert!(result.is_ok());
        let output = result.expect("should succeed");
        assert!(output.output.contains("hello"));
        assert_eq!(output.exit_code, 0);
        rx.close();
        while rx.recv().await.is_some() {}
    }

    #[tokio::test]
    async fn execute_failure() {
        let executor = LocalCommandExecutor;
        let (tx, mut rx) = mpsc::channel(100);
        let spec = CommandSpec::shell("exit 1");
        let result = executor.execute(&spec, &tx).await;
        assert!(result.is_err());
        rx.close();
        while rx.recv().await.is_some() {}
    }

    #[tokio::test]
    async fn execute_quiet_success() {
        let executor = LocalCommandExecutor;
        let spec = CommandSpec::exec("echo", ["quiet test".to_string()]);
        let result = executor.execute_quiet(&spec).await;
        assert!(result.is_ok());
        let output = result.expect("should succeed");
        assert!(output.output.contains("quiet test"));
        assert_eq!(output.exit_code, 0);
    }

    #[tokio::test]
    async fn execute_quiet_failure() {
        let executor = LocalCommandExecutor;
        let spec = CommandSpec::exec("false", Vec::<String>::new());
        let result = executor.execute_quiet(&spec).await;
        assert!(result.is_err());
    }

    // ── Timeout tests ─────────────────────────────────────────────────

    #[test]
    fn command_spec_no_timeout_by_default() {
        let spec = CommandSpec::exec("echo", Vec::<String>::new());
        assert!(spec.timeout.is_none());
    }

    #[test]
    fn command_spec_with_timeout_builder() {
        let spec =
            CommandSpec::exec("echo", Vec::<String>::new()).with_timeout(Duration::from_secs(5));
        assert_eq!(spec.timeout, Some(Duration::from_secs(5)));
    }

    /// Kill-path test: real child + real short timeout (documented exception
    /// in docs/development/testing.md — a paused clock auto-advances while
    /// the runtime waits on real process I/O).
    #[tokio::test]
    async fn execute_quiet_timeout_fires() {
        let spec = CommandSpec::exec("sleep", ["100".to_string()])
            .with_timeout(Duration::from_millis(200));
        let executor = LocalCommandExecutor;
        let result = executor.execute_quiet(&spec).await;
        assert!(
            matches!(
                result.unwrap_err().current_context(),
                CommandError::TimedOut
            ),
            "expected TimedOut error"
        );
    }

    /// Kill-path test: real child + real short timeout (documented exception
    /// in docs/development/testing.md — a paused clock auto-advances while
    /// the runtime waits on real process I/O).
    #[tokio::test]
    async fn execute_timeout_fires() {
        let spec = CommandSpec::exec("sleep", ["100".to_string()])
            .with_timeout(Duration::from_millis(200));
        let executor = LocalCommandExecutor;
        let (tx, mut rx) = mpsc::channel(100);
        let result = executor.execute(&spec, &tx).await;
        assert!(
            matches!(
                result.unwrap_err().current_context(),
                CommandError::TimedOut
            ),
            "expected TimedOut error"
        );
        rx.close();
        while rx.recv().await.is_some() {}
    }

    #[tokio::test]
    async fn execute_quiet_no_timeout_succeeds() {
        let spec = CommandSpec::exec("echo", ["no timeout".to_string()]);
        let executor = LocalCommandExecutor;
        let result = executor.execute_quiet(&spec).await;
        assert!(result.is_ok());
        assert!(result.unwrap().output.contains("no timeout"));
    }

    // ── NoopCommandExecutor tests ────────────────────────────────────

    #[tokio::test]
    async fn noop_executor_returns_error_on_execute() {
        let executor = NoopCommandExecutor;
        let spec = CommandSpec::exec("echo", ["hello".to_string()]);
        let (tx, _rx) = mpsc::channel(1);
        let result = executor.execute(&spec, &tx).await;
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err().current_context(),
            CommandError::UnsupportedOperation(_)
        ));
    }

    #[tokio::test]
    async fn noop_executor_returns_error_on_execute_quiet() {
        let executor = NoopCommandExecutor;
        let spec = CommandSpec::exec("echo", ["hello".to_string()]);
        let result = executor.execute_quiet(&spec).await;
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err().current_context(),
            CommandError::UnsupportedOperation(_)
        ));
    }
}
