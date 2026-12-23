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
use std::time::Duration;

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
        run_remote_on(&*self.inner.session, spec, output_tx, log_failures).await
    }
}

/// The two session operations `run_remote_on` needs; a seam so the wrapper
/// wiring is testable without an SSH server.
#[async_trait]
pub(crate) trait RemoteExec: Send + Sync {
    /// See [`SshSession::timeout_wrapper_path`].
    async fn timeout_wrapper_path(&self) -> Option<String>;

    /// See [`SshSession::exec_command_streaming_outcome`].
    async fn exec_command_streaming_outcome(
        &self,
        command: &str,
        output_tx: Option<&mpsc::Sender<UpdateOutputLine>>,
        timeout: Option<Duration>,
    ) -> crate::error::Result<StreamingOutcome>;
}

#[async_trait]
impl RemoteExec for SshSession {
    async fn timeout_wrapper_path(&self) -> Option<String> {
        SshSession::timeout_wrapper_path(self).await
    }

    async fn exec_command_streaming_outcome(
        &self,
        command: &str,
        output_tx: Option<&mpsc::Sender<UpdateOutputLine>>,
        timeout: Option<Duration>,
    ) -> crate::error::Result<StreamingOutcome> {
        SshSession::exec_command_streaming_outcome(self, command, output_tx, timeout).await
    }
}

/// Body of [`PosixSshCommandExecutor::run_remote`], generic over the session.
pub(crate) async fn run_remote_on<S: RemoteExec>(
    session: &S,
    spec: &CommandSpec,
    output_tx: Option<&mpsc::Sender<UpdateOutputLine>>,
    log_failures: bool,
) -> uptrakit_command::Result<CommandOutput> {
    let resolved = spec.timeout.unwrap_or(DEFAULT_COMMAND_TIMEOUT);
    let wrapper = if wrapper_eligible(spec) {
        session
            .timeout_wrapper_path()
            .await
            .map(|timeout_path| uptrakit_command::RemoteTimeoutWrapper::new(timeout_path, resolved))
    } else {
        None
    };
    let wrapper_applied = wrapper.is_some();
    let remote_cmd = uptrakit_command::build_remote_command_string_wrapped(spec, wrapper.as_ref())?;
    tracing::debug!(cmd_len = remote_cmd.len(), "executing remote SSH command");

    let started = tokio::time::Instant::now();
    let fut = session.exec_command_streaming_outcome(&remote_cmd, output_tx, Some(resolved));

    let result = match fut.await {
        Ok(outcome) => {
            let result = outcome_into_result(outcome, wrapper_applied)?;
            let (program, _) = spec.resolve()?;
            uptrakit_command::warn_slow_command(&program, started.elapsed(), resolved);
            result
        }
        Err(e) if matches!(e.current_context(), Error::SshCommandTimedOut(_)) => {
            bail!(local_deadline_error(wrapper_applied));
        }
        Err(e) => {
            bail!(CommandError::CommandSpawn(std::io::Error::other(
                e.to_string()
            )));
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
        // Not wrapped in timeout(1): drive_interactive_ssh_session owns the
        // interactive deadline, and the PTY session gets SIGHUP when the
        // channel closes.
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

/// Whether this spec may carry the remote `timeout(1)` wrapper. Privileged
/// specs never do — also when the executor runs as root and no `sudo`
/// rewrite happens: the sudoers `TIMEOUT=` backstop bounds the root side.
/// `sudo` front-ends (specs that `apply_sudo` already rewrote to
/// `privileged: false`, program `sudo`) are excluded too: wrapping `sudo`
/// would kill the front-end and leave the root child running.
fn wrapper_eligible(spec: &CommandSpec) -> bool {
    if spec.privileged {
        return false;
    }
    resolved_program_allows_wrapper(spec.resolve())
}

/// A spec that cannot be resolved (it will not render either) and a `sudo`
/// front-end are both ineligible for the wrapper.
fn resolved_program_allows_wrapper(
    resolved: uptrakit_command::Result<(String, Vec<String>)>,
) -> bool {
    matches!(resolved, Ok((program, _)) if program != "sudo")
}

/// GNU `timeout` reports 124 (deadline, TERM delivered) or 137 (128+9: the
/// `-k` escalation SIGKILLed). Trust these as deadline markers only when this
/// execution carried the wrapper — a program's own 124 must keep surfacing
/// as `CommandFailed(124)`.
fn wrapper_deadline_exit(wrapper_applied: bool, exit_code: u32) -> bool {
    wrapper_applied && matches!(exit_code, 124 | 137)
}

/// Whether a remote signal death is the wrapper's own deadline kill. GNU
/// `timeout -k` SIGKILLs its whole process group, itself included, so when
/// the remote shell exec'd the wrapper the session ends with exit-signal
/// `KILL` and no exit status. A foreign SIGKILL of a wrapped command (for
/// example the OOM killer) also lands here; both outcomes are retryable.
fn wrapper_deadline_signal(wrapper_applied: bool, signal_name: &str) -> bool {
    wrapper_applied && signal_name == "KILL"
}

/// Error for a command whose LOCAL SSH deadline fired. The local timer
/// starts before the remote one and uses the same budget, so it normally
/// fires first. With the wrapper, the remote process ends at its own
/// deadline moments later: `TimedOut`. Without it (privileged or `sudo`
/// specs, hosts that failed the probe), the remote process keeps running
/// after the channel closes — a non-PTY session gets no SIGHUP — so the
/// process is abandoned: `TimedOutUnkillable`, which is not retryable (a
/// retry would stack a second run on the first, for example on a package
/// manager lock).
fn local_deadline_error(wrapper_applied: bool) -> CommandError {
    if wrapper_applied {
        CommandError::TimedOut
    } else {
        CommandError::TimedOutUnkillable
    }
}

/// Maps a finished remote execution to its result. A signal death with no
/// exit status becomes `TimedOut` (the wrapper's own kill) or
/// `KilledBySignal`; a wrapper deadline exit code becomes `TimedOut`;
/// anything else passes through. Runs before failed-output logging so a
/// deadline is not logged as a command failure.
fn outcome_into_result(
    outcome: StreamingOutcome,
    wrapper_applied: bool,
) -> uptrakit_command::Result<RemoteCommandResult> {
    if let Some(name) = outcome.killed_by_signal.as_deref() {
        if wrapper_deadline_signal(wrapper_applied, name) {
            bail!(CommandError::TimedOut);
        }
        bail!(CommandError::KilledBySignal(ssh_signal_number(name)));
    }
    if wrapper_deadline_exit(wrapper_applied, outcome.result.exit_code) {
        bail!(CommandError::TimedOut);
    }
    Ok(outcome.result)
}

/// Map an SSH `exit-signal` name (RFC 4254 §6.10, no "SIG" prefix; here the
/// Debug text of `russh::Sig`) to the local signal number. `0` means "signal
/// unknown": names with no common mapping, and `Custom("…")` values.
pub(crate) fn ssh_signal_number(name: &str) -> i32 {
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
#[cfg(any(test, feature = "interactive"))]
pub(crate) fn build_remote_command_string(spec: &CommandSpec) -> uptrakit_command::Result<String> {
    uptrakit_command::build_remote_command_string(spec)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn outcome(exit_code: u32, signal: Option<&str>) -> StreamingOutcome {
        StreamingOutcome {
            result: RemoteCommandResult {
                stdout: String::new(),
                stderr: String::new(),
                exit_code,
            },
            killed_by_signal: signal.map(str::to_owned),
        }
    }

    #[test]
    fn outcome_maps_wrapper_deadline_exit_and_signal_only_when_wrapped() {
        for code in [124, 137] {
            let err = outcome_into_result(outcome(code, None), true).expect_err("deadline");
            assert!(
                matches!(err.current_context(), CommandError::TimedOut),
                "{code}"
            );
            let ok = outcome_into_result(outcome(code, None), false).expect("unwrapped passes");
            assert_eq!(ok.exit_code, code);
        }
        let err = outcome_into_result(outcome(u32::MAX, Some("KILL")), true).expect_err("kill");
        assert!(matches!(err.current_context(), CommandError::TimedOut));
        let err = outcome_into_result(outcome(u32::MAX, Some("KILL")), false).expect_err("kill");
        assert!(matches!(
            err.current_context(),
            CommandError::KilledBySignal(9)
        ));
        let err = outcome_into_result(outcome(u32::MAX, Some("TERM")), true).expect_err("term");
        assert!(matches!(
            err.current_context(),
            CommandError::KilledBySignal(15)
        ));
        let ok = outcome_into_result(outcome(1, None), true).expect("plain failure passes");
        assert_eq!(ok.exit_code, 1);
    }

    #[test]
    fn unresolvable_spec_is_not_wrapper_eligible() {
        let unresolved: uptrakit_command::Result<(String, Vec<String>)> =
            Err(report!(CommandError::UnsupportedShell("fish".to_string())));
        assert!(!resolved_program_allows_wrapper(unresolved));
        assert!(resolved_program_allows_wrapper(Ok((
            "ls".to_string(),
            Vec::new()
        ))));
        assert!(!resolved_program_allows_wrapper(Ok((
            "sudo".to_string(),
            Vec::new()
        ))));
    }

    /// Scripted session recording the probe-call count and every
    /// `(command, local timeout)` it receives.
    struct FakeSession {
        probe: Option<String>,
        probe_calls: AtomicUsize,
        reply: parking_lot::Mutex<Option<crate::error::Result<StreamingOutcome>>>,
        seen: parking_lot::Mutex<Vec<(String, Option<Duration>)>>,
        channel_seen: parking_lot::Mutex<Vec<bool>>,
    }

    impl FakeSession {
        fn new(probe: Option<&str>, reply: crate::error::Result<StreamingOutcome>) -> Self {
            Self {
                probe: probe.map(str::to_owned),
                probe_calls: AtomicUsize::new(0),
                reply: parking_lot::Mutex::new(Some(reply)),
                seen: parking_lot::Mutex::new(Vec::new()),
                channel_seen: parking_lot::Mutex::new(Vec::new()),
            }
        }

        fn gnu_ok() -> Self {
            Self::new(Some("/usr/bin/timeout"), Ok(outcome(0, None)))
        }

        fn seen(&self) -> Vec<(String, Option<Duration>)> {
            self.seen.lock().clone()
        }
    }

    #[async_trait]
    impl RemoteExec for FakeSession {
        async fn timeout_wrapper_path(&self) -> Option<String> {
            self.probe_calls.fetch_add(1, Ordering::SeqCst);
            self.probe.clone()
        }

        async fn exec_command_streaming_outcome(
            &self,
            command: &str,
            output_tx: Option<&mpsc::Sender<UpdateOutputLine>>,
            timeout: Option<Duration>,
        ) -> crate::error::Result<StreamingOutcome> {
            self.channel_seen.lock().push(output_tx.is_some());
            self.seen.lock().push((command.to_owned(), timeout));
            self.reply
                .lock()
                .take()
                .unwrap_or_else(|| Err(report!(Error::SshCommandTimedOut(Duration::ZERO))))
        }
    }

    fn plain_ls(timeout: Option<Duration>) -> CommandSpec {
        let mut spec = CommandSpec::exec("ls", Vec::<String>::new());
        spec.timeout = timeout;
        spec
    }

    fn deadline_error() -> crate::error::Result<StreamingOutcome> {
        Err(report!(Error::SshCommandTimedOut(Duration::from_millis(
            1500
        ))))
    }

    #[tokio::test]
    async fn run_remote_on_wraps_plain_spec_with_resolved_budget_and_local_deadline() {
        let session = FakeSession::gnu_ok();
        let spec = plain_ls(Some(Duration::from_millis(1500)));
        run_remote_on(&session, &spec, None, false)
            .await
            .expect("exit 0");
        assert_eq!(session.probe_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            session.seen(),
            vec![(
                "'/usr/bin/timeout' -k 10 2 'ls'".to_string(),
                Some(Duration::from_millis(1500))
            )]
        );
    }

    /// Session whose command completes after a fixed time.
    struct SlowSession(Duration);

    #[async_trait]
    impl RemoteExec for SlowSession {
        async fn timeout_wrapper_path(&self) -> Option<String> {
            None
        }

        async fn exec_command_streaming_outcome(
            &self,
            _command: &str,
            _output_tx: Option<&mpsc::Sender<UpdateOutputLine>>,
            _timeout: Option<Duration>,
        ) -> crate::error::Result<StreamingOutcome> {
            tokio::time::sleep(self.0).await;
            Ok(outcome(0, None))
        }
    }

    /// The event comes from `uptrakit-command`, and `traced_test` records only
    /// this crate. So the test installs its own subscriber.
    #[tokio::test(start_paused = true)]
    async fn run_remote_on_logs_a_command_that_completes_above_80_percent() {
        let log = tempfile::NamedTempFile::new().expect("log file");
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(log.reopen().expect("log writer"))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let spec = plain_ls(Some(Duration::from_secs(100)));
        for secs in [80, 85] {
            run_remote_on(&SlowSession(Duration::from_secs(secs)), &spec, None, false)
                .await
                .expect("exit 0");
        }
        let logged = std::fs::read_to_string(log.path()).expect("read the log");
        let hits = logged
            .lines()
            .filter(|line| line.contains("command completed above 80% of its budget"))
            .collect::<Vec<_>>();
        assert_eq!(hits.len(), 1, "{logged}");
        for part in [
            "WARN",
            "program=\"ls\"",
            "duration_secs=85",
            "timeout_secs=100",
        ] {
            assert!(hits[0].contains(part), "{part} is missing in {}", hits[0]);
        }
    }

    #[tokio::test]
    async fn run_remote_on_defaults_budget_to_default_command_timeout() {
        let session = FakeSession::gnu_ok();
        run_remote_on(&session, &plain_ls(None), None, false)
            .await
            .expect("exit 0");
        // DEFAULT_COMMAND_TIMEOUT is 600 s (literal oracle, independent).
        assert_eq!(
            session.seen(),
            vec![(
                "'/usr/bin/timeout' -k 10 600 'ls'".to_string(),
                Some(Duration::from_secs(600))
            )]
        );
    }

    #[tokio::test]
    async fn run_remote_on_never_probes_or_wraps_privileged_and_sudo_specs() {
        let privileged = plain_ls(None).privileged();
        let sudo = CommandSpec::exec(
            "sudo",
            vec!["-n".to_string(), "--".to_string(), "apt-get".to_string()],
        );
        for (spec, expected) in [(privileged, "'ls'"), (sudo, "'sudo' '-n' '--' 'apt-get'")] {
            let session = FakeSession::gnu_ok();
            run_remote_on(&session, &spec, None, false)
                .await
                .expect("exit 0");
            assert_eq!(session.probe_calls.load(Ordering::SeqCst), 0, "{expected}");
            assert_eq!(session.seen()[0].0, expected);
        }
    }

    #[tokio::test]
    async fn run_remote_on_leaves_command_unwrapped_when_probe_fails() {
        let session = FakeSession::new(None, Ok(outcome(0, None)));
        run_remote_on(&session, &plain_ls(None), None, false)
            .await
            .expect("exit 0");
        assert_eq!(session.probe_calls.load(Ordering::SeqCst), 1);
        assert_eq!(session.seen()[0].0, "'ls'");
    }

    #[tokio::test]
    async fn run_remote_on_returns_stdout_then_stderr_on_success() {
        let reply = Ok(StreamingOutcome {
            result: RemoteCommandResult {
                stdout: "out\n".to_owned(),
                stderr: "err\n".to_owned(),
                exit_code: 0,
            },
            killed_by_signal: None,
        });
        let session = FakeSession::new(None, reply);
        let got = run_remote_on(&session, &plain_ls(None), None, false)
            .await
            .expect("exit 0");
        assert_eq!(got.output, "out\nerr\n");
        assert_eq!(got.exit_code, 0);
    }

    #[tokio::test]
    async fn run_remote_on_forwards_output_channel_to_session() {
        let (tx, _rx) = mpsc::channel::<UpdateOutputLine>(4);
        let with = FakeSession::gnu_ok();
        run_remote_on(&with, &plain_ls(None), Some(&tx), false)
            .await
            .expect("exit 0");
        assert_eq!(*with.channel_seen.lock(), vec![true]);

        let without = FakeSession::gnu_ok();
        run_remote_on(&without, &plain_ls(None), None, false)
            .await
            .expect("exit 0");
        assert_eq!(*without.channel_seen.lock(), vec![false]);
    }

    #[tokio::test]
    async fn run_remote_on_maps_non_deadline_exec_error_to_command_spawn() {
        let session =
            FakeSession::new(None, Err(report!(Error::HostNotFound("boxy-7".to_owned()))));
        let err = run_remote_on(&session, &plain_ls(None), None, false)
            .await
            .expect_err("transport error");
        match err.current_context() {
            CommandError::CommandSpawn(io) => {
                assert_eq!(io.kind(), std::io::ErrorKind::Other);
                assert!(io.to_string().contains("boxy-7"), "{io}");
            }
            other => panic!("expected CommandSpawn, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn run_remote_on_maps_exit_1_to_command_failed() {
        let session = FakeSession::new(None, Ok(outcome(1, None)));
        let err = run_remote_on(&session, &plain_ls(None), None, false)
            .await
            .expect_err("failure");
        assert!(
            matches!(err.current_context(), CommandError::CommandFailed(1)),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn run_remote_on_maps_exit_code_above_i32_max_to_minus_one() {
        let session = FakeSession::new(None, Ok(outcome(2_147_483_648, None)));
        let err = run_remote_on(&session, &plain_ls(None), None, false)
            .await
            .expect_err("failure");
        assert!(
            matches!(err.current_context(), CommandError::CommandFailed(-1)),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn run_remote_on_maps_local_deadline_by_wrapper_state() {
        let wrapped = FakeSession::new(Some("/usr/bin/timeout"), deadline_error());
        let err = run_remote_on(&wrapped, &plain_ls(None), None, false)
            .await
            .expect_err("deadline");
        assert!(matches!(err.current_context(), CommandError::TimedOut));
        let unwrapped = FakeSession::new(None, deadline_error());
        let err = run_remote_on(&unwrapped, &plain_ls(None), None, false)
            .await
            .expect_err("deadline");
        assert!(matches!(
            err.current_context(),
            CommandError::TimedOutUnkillable
        ));
    }

    #[tokio::test]
    async fn run_remote_on_maps_exit_124_by_wrapper_state() {
        let wrapped = FakeSession::new(Some("/usr/bin/timeout"), Ok(outcome(124, None)));
        let err = run_remote_on(&wrapped, &plain_ls(None), None, false)
            .await
            .expect_err("deadline exit");
        assert!(matches!(err.current_context(), CommandError::TimedOut));
        let unwrapped = FakeSession::new(None, Ok(outcome(124, None)));
        let err = run_remote_on(&unwrapped, &plain_ls(None), None, false)
            .await
            .expect_err("plain failure");
        assert!(matches!(
            err.current_context(),
            CommandError::CommandFailed(124)
        ));
    }

    #[tokio::test]
    async fn run_remote_on_maps_kill_signal_by_wrapper_state() {
        let kill = || Ok(outcome(u32::MAX, Some("KILL")));
        let wrapped = FakeSession::new(Some("/usr/bin/timeout"), kill());
        let err = run_remote_on(&wrapped, &plain_ls(None), None, false)
            .await
            .expect_err("kill");
        assert!(matches!(err.current_context(), CommandError::TimedOut));
        let unwrapped = FakeSession::new(None, kill());
        let err = run_remote_on(&unwrapped, &plain_ls(None), None, false)
            .await
            .expect_err("kill");
        assert!(matches!(
            err.current_context(),
            CommandError::KilledBySignal(9)
        ));
    }

    #[test]
    fn wrapper_eligible_refuses_privileged_and_sudo_specs() {
        let plain = CommandSpec::exec("ls", Vec::<String>::new());
        assert!(wrapper_eligible(&plain));
        assert!(!wrapper_eligible(&plain.clone().privileged()));
        let sudo = CommandSpec::exec(
            "sudo",
            vec!["-n".to_string(), "--".to_string(), "apt-get".to_string()],
        );
        assert!(!wrapper_eligible(&sudo));
    }

    #[test]
    fn wrapper_deadline_exit_only_when_wrapper_applied() {
        assert!(wrapper_deadline_exit(true, 124));
        assert!(wrapper_deadline_exit(true, 137));
        assert!(!wrapper_deadline_exit(false, 124));
        assert!(!wrapper_deadline_exit(true, 1));
        assert!(!wrapper_deadline_exit(true, 143));
    }

    #[test]
    fn wrapper_deadline_signal_only_for_kill_when_wrapped() {
        assert!(wrapper_deadline_signal(true, "KILL"));
        assert!(!wrapper_deadline_signal(false, "KILL"));
        assert!(!wrapper_deadline_signal(true, "TERM"));
    }

    #[test]
    fn local_deadline_error_is_unkillable_without_wrapper() {
        assert!(matches!(local_deadline_error(true), CommandError::TimedOut));
        assert!(matches!(
            local_deadline_error(false),
            CommandError::TimedOutUnkillable
        ));
    }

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
        let err = outcome_into_result(outcome, false).expect_err("signal death is an error");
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
        let result = outcome_into_result(outcome, false).expect("no signal is Ok");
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
