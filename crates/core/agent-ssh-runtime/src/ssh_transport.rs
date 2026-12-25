//! SSH client wrapper for the bootstrap workflow.
//!
//! Provides [`connect_and_authenticate`] for establishing an SSH session and
//! [`SshSession::exec_command`] for running remote commands. Host key
//! verification supports both strict fingerprint pinning and
//! trust-on-first-use (TOFU).

use std::sync::Arc;
use std::time::Duration;

use rootcause::prelude::*;
use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::agent::client::AgentClient;
use russh::keys::key::PrivateKeyWithHashAlg;
use russh::keys::ssh_key::Algorithm;
use russh::keys::ssh_key::HashAlg;
use russh::keys::{self, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect, MethodKind};
use tokio::sync::{Mutex, mpsc};
use uptrakit_command::{DEFAULT_COMMAND_TIMEOUT, UpdateOutputLine};
use uptrakit_shared_types::OutputStreamType;

use crate::error::{Error, Result};

// ── Raw exec error ────────────────────────────────────────────────────

/// Error from a raw SSH exec or SFTP operation.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SshExecError {
    #[error("SSH exec failed: {0}")]
    Exec(String),
    #[error("SSH exec timed out")]
    TimedOut,
}

/// Maximum accumulated output size (10 MB) to prevent OOM from runaway commands.
const MAX_OUTPUT_BYTES: usize = 10 * 1024 * 1024;

/// Timeout for the pre-connect SSH banner peek. Tight bound so a slow peek
/// does not extend the bootstrap latency budget — fall through to the shell
/// probe if the server is sluggish.
const BANNER_PEEK_TIMEOUT: Duration = Duration::from_secs(2);

/// SSH client keepalive interval: send keep-alive messages every 15 seconds.
/// Detects dead/zombie SSH peers on the agent side.
const SSH_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// SSH client keepalive max: allow up to 4 consecutive keepalive messages
/// without a response before closing the connection.
const SSH_KEEPALIVE_MAX: usize = 4;

/// Header whose value is a bearer credential and must never reach a log line.
const SENSITIVE_HEADER: &str = "authorization:";

/// Replacement written in place of a redacted header value.
const REDACTION: &str = " <redacted>";

/// Mask credential-bearing header values before a command string is traced.
///
/// A remote command is handed to the peer's shell as a single string, so a
/// caller that must present a bearer credential — the PVE on-node token proof
/// in `uptrakit_plugin_infrastructure_proxmox::pve_setup::prove_token_on_node`
/// — has no way to keep the secret out of `command`. Redaction therefore
/// happens here, at the only place the string is logged, instead of relying on
/// every present and future call site to police itself.
///
/// The value runs to the quote that closes the header argument (or to the end
/// of the line when the argument is unquoted), which is what both `curl -H`
/// forms produce.
fn redact_for_log(command: &str) -> std::borrow::Cow<'_, str> {
    if !command.to_ascii_lowercase().contains(SENSITIVE_HEADER) {
        return std::borrow::Cow::Borrowed(command);
    }
    let header_len = SENSITIVE_HEADER.chars().count();
    let mut out = String::with_capacity(command.len());
    let mut tail = String::with_capacity(SENSITIVE_HEADER.len());
    let mut skipping = false;
    for ch in command.chars() {
        if skipping {
            // The closing quote (or newline) ends the header argument; it is
            // structure, not secret, so it is kept.
            if matches!(ch, '\'' | '"' | '\n') {
                skipping = false;
                out.push(ch);
            }
            continue;
        }
        out.push(ch);
        tail.push(ch.to_ascii_lowercase());
        while tail.chars().count() > header_len {
            tail.remove(0);
        }
        if tail == SENSITIVE_HEADER {
            out.push_str(REDACTION);
            tail.clear();
            skipping = true;
        }
    }
    std::borrow::Cow::Owned(out)
}

// ── Configuration types ──────────────────────────────────────────────

/// Builds an SSH client configuration with keepalive enabled.
///
/// Keepalive sends periodic messages every [`SSH_KEEPALIVE_INTERVAL`] seconds
/// and closes the connection after [`SSH_KEEPALIVE_MAX`] consecutive
/// unanswered messages. This detects dead/zombie SSH peers on the agent side.
///
/// Note: [`inactivity_timeout`](client::Config::inactivity_timeout) is left as
/// `None` to allow graceful detection via keepalive instead of a hard timeout.
fn build_ssh_client_config() -> client::Config {
    let mut config = client::Config::default();
    config.keepalive_interval = Some(SSH_KEEPALIVE_INTERVAL);
    config.keepalive_max = SSH_KEEPALIVE_MAX;
    config
}

/// SSH connection configuration.
pub(crate) struct SshConnectionConfig {
    pub hostname: String,
    pub port: u16,
    pub connect_timeout: Duration,
}

/// Authentication method for the SSH session.
pub(crate) enum AuthMethod<'a> {
    Password(&'a str),
    PrivateKey(&'a str),
    /// Authenticate using keys from the local SSH agent (`SSH_AUTH_SOCK`).
    Agent,
}

/// Result of executing a remote command.
#[derive(Debug)]
pub(crate) struct RemoteCommandResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: u32,
}

// ── Handler ──────────────────────────────────────────────────────────

/// Client handler for host key verification (private — callers see [`SshSession`]).
struct BootstrapHandler {
    expected_fingerprint: Option<String>,
    observed_fingerprint: Arc<Mutex<Option<String>>>,
    hostname: String,
}

impl client::Handler for BootstrapHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        // Bootstrap trust is fingerprint-only (TOFU or a pinned expected
        // fingerprint); it has no notion of certificate-authority trust,
        // validity windows, or principals. A certificate is therefore always
        // rejected rather than silently degraded to "fingerprint of the
        // embedded key", which would accept a certificate this fingerprint
        // model cannot actually validate. A server only presents one when the
        // client advertises a `*-cert-v01@openssh.com` host-key algorithm, and
        // `Preferred::host_key_certificates` is left at its empty default, so
        // this arm guards a case negotiation does not currently produce.
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_public_key else {
            tracing::warn!(
                hostname = %self.hostname,
                "rejecting SSH host certificate: fingerprint-based verification does not support certificate trust",
            );
            return Ok(false);
        };

        let fingerprint = compute_fingerprint(key);

        if let Some(ref expected) = self.expected_fingerprint {
            let matches = fingerprint == *expected;
            if matches {
                tracing::debug!(
                    hostname = %self.hostname,
                    fingerprint = %fingerprint,
                    "host key fingerprint verified"
                );
                let mut fp = self.observed_fingerprint.lock().await;
                *fp = Some(fingerprint);
            }
            Ok(matches)
        } else {
            // TOFU: accept and record.
            tracing::info!(
                hostname = %self.hostname,
                fingerprint = %fingerprint,
                "accepting host key via trust-on-first-use (TOFU)"
            );
            let mut fp = self.observed_fingerprint.lock().await;
            *fp = Some(fingerprint);
            Ok(true)
        }
    }
}

// ── Line buffer ──────────────────────────────────────────────────────

/// Converts arbitrary byte chunks from SSH channel data into
/// line-delimited output, sending complete lines to an optional
/// [`mpsc::Sender<UpdateOutputLine>`] in real time.
pub(crate) struct LineBuffer {
    /// Partial line not yet terminated by `\n`.
    partial: String,
    /// Accumulated full output (stdout or stderr).
    accumulated: String,
    /// Total bytes accumulated (for enforcing the output limit).
    total_bytes: usize,
    /// Whether accumulated output has been truncated due to exceeding the limit.
    truncated: bool,
    /// Which output stream this buffer represents.
    stream: OutputStreamType,
    /// Optional channel for streaming lines in real time.
    sender: Option<mpsc::Sender<UpdateOutputLine>>,
}

impl LineBuffer {
    /// Create a new `LineBuffer` for the given stream.
    fn new(stream: OutputStreamType, sender: Option<mpsc::Sender<UpdateOutputLine>>) -> Self {
        Self {
            partial: String::new(),
            accumulated: String::new(),
            total_bytes: 0,
            truncated: false,
            stream,
            sender,
        }
    }

    /// Push raw bytes into the buffer. Complete lines are sent to the
    /// channel (if present) and appended to the accumulated output.
    fn push(&mut self, data: &[u8]) {
        let text = String::from_utf8_lossy(data);
        for ch in text.chars() {
            if ch == '\n' {
                // Complete line — send and accumulate.
                if let Some(ref tx) = self.sender {
                    // Best-effort live streaming: drop the line when the channel
                    // is full (consumer >= capacity behind) or closed (subscriber
                    // gone). The authoritative full output is still accumulated
                    // below and returned in RemoteCommandResult, so a dropped live
                    // line loses nothing durable — and a non-blocking send can
                    // never stall the read loop or defeat the command deadline.
                    // Mirrors the interactive PTY path.
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "try_send failures (Full or Closed) are expected — a full channel means the consumer is behind and a closed one means the subscriber disconnected; recovery is impossible and the loss is harmless because the accumulated output is still returned"
                    )]
                    let _ = tx.try_send(UpdateOutputLine {
                        text: self.partial.clone(),
                        stream: self.stream,
                    });
                }
                if self.total_bytes < MAX_OUTPUT_BYTES {
                    self.accumulated.push_str(&self.partial);
                    self.accumulated.push('\n');
                    self.total_bytes += self.partial.len() + 1;
                } else if !self.truncated {
                    self.truncated = true;
                    tracing::warn!(
                        stream = ?self.stream,
                        "output exceeded {MAX_OUTPUT_BYTES} bytes, truncating accumulation"
                    );
                    self.accumulated.push_str("\n[output truncated at 10 MB]\n");
                }
                self.partial.clear();
            } else {
                self.partial.push(ch);
            }
        }
    }

    /// Flush any remaining partial line. Call once after the channel
    /// closes to capture trailing output without a terminating newline.
    fn flush(&mut self) {
        if !self.partial.is_empty() {
            if let Some(ref tx) = self.sender {
                // See `push` above for why this is a non-blocking, best-effort send.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "try_send failures (Full or Closed) are expected — a full channel means the consumer is behind and a closed one means the subscriber disconnected; recovery is impossible and the loss is harmless because the accumulated output is still returned"
                )]
                let _ = tx.try_send(UpdateOutputLine {
                    text: self.partial.clone(),
                    stream: self.stream,
                });
            }
            if self.total_bytes < MAX_OUTPUT_BYTES {
                self.accumulated.push_str(&self.partial);
                self.accumulated.push('\n');
                self.total_bytes += self.partial.len() + 1;
            } else if !self.truncated {
                self.truncated = true;
                tracing::warn!(
                    stream = ?self.stream,
                    "output exceeded {MAX_OUTPUT_BYTES} bytes, truncating accumulation"
                );
                self.accumulated.push_str("\n[output truncated at 10 MB]\n");
            }
            self.partial.clear();
        }
    }

    /// Consume the buffer and return the accumulated output.
    fn into_output(self) -> String {
        self.accumulated
    }
}

/// Bound a channel-setup await by the same fixed deadline as the read loop.
async fn setup_bounded<T>(
    deadline: Option<(Duration, tokio::time::Instant)>,
    fut: impl std::future::Future<Output = T>,
) -> Result<T> {
    match deadline {
        Some((d, at)) => tokio::time::timeout_at(at, fut)
            .await
            .map_err(|_elapsed| report!(Error::SshCommandTimedOut(d))),
        None => Ok(fut.await),
    }
}

/// Whether the read loop may terminate before `Close`: the server has
/// signalled both stream end (`Eof`) and command completion (`ExitStatus`),
/// in either arrival order. `ExitStatus` alone is NOT sufficient — output
/// may still be in flight; a server that never sends `Eof`/`Close` after
/// `ExitStatus` is bounded by the command deadline instead.
fn remote_command_finished(eof_seen: bool, exit_code: Option<u32>) -> bool {
    eof_seen && exit_code.is_some()
}

/// Whether the post-SIGINT drain on an interactive deadline is over: the
/// remote reported its exit (`ExitStatus`), closed its side (`Eof`/`Close`),
/// or the channel ended (`None`). Output messages keep the drain running.
#[cfg(feature = "interactive")]
fn sigint_drain_finished(msg: Option<&ChannelMsg>) -> bool {
    matches!(
        msg,
        None | Some(ChannelMsg::ExitStatus { .. } | ChannelMsg::Eof | ChannelMsg::Close)
    )
}

/// Behavioural verdict of the remote `timeout(1)` probe: `timeout -k 1 1 true`
/// must exit 0 (BusyBox < 1.30 and toybox reject `-k`) AND an expired
/// `timeout -k 1 0.2 sleep 5` must exit 124 — BusyBox >= 1.30 passes the first
/// check but reports expiry as 143, which the 124/137 mapping would misreport
/// as `CommandFailed(143)`.
fn timeout_probe_passes(noop_exit: u32, expiry_exit: u32) -> bool {
    noop_exit == 0 && expiry_exit == 124
}

/// Deadline for each of the three `timeout(1)` probe commands. The probe
/// runs before the first real command of a session, so a hung probe must
/// not consume that command's budget. A probe that times out disables the
/// wrapper for the session.
const TIMEOUT_PROBE_STEP_BUDGET: Duration = Duration::from_secs(10);

/// Extracts the `timeout` binary path from `command -v timeout` output.
/// The output is remote-reported, so only one absolute path with no control
/// characters is accepted (aliases, functions, bare names and multi-line
/// output are rejected). The caller still shell-escapes the path.
fn parse_probed_timeout_path(stdout: &str) -> Option<String> {
    let path = stdout.trim();
    (path.starts_with('/') && !path.chars().any(char::is_control)).then(|| path.to_string())
}

/// Runs the three-step `timeout(1)` probe through `exec`, which executes one
/// remote command under the given deadline. `Some(path)` (unescaped) when the
/// remote has a GNU-compatible `timeout`; any failure or exec error is `None`.
async fn probe_timeout_path<F, Fut>(mut exec: F) -> Option<String>
where
    F: FnMut(String, Duration) -> Fut,
    Fut: Future<Output = Result<RemoteCommandResult>>,
{
    let lookup = exec("command -v timeout".to_string(), TIMEOUT_PROBE_STEP_BUDGET)
        .await
        .ok()?;
    if lookup.exit_code != 0 {
        return None;
    }
    let path = parse_probed_timeout_path(&lookup.stdout)?;
    let escaped = uptrakit_command::shell_escape(&path);
    let noop = exec(format!("{escaped} -k 1 1 true"), TIMEOUT_PROBE_STEP_BUDGET)
        .await
        .ok()?;
    let expiry = exec(
        format!("{escaped} -k 1 0.2 sleep 5"),
        TIMEOUT_PROBE_STEP_BUDGET,
    )
    .await
    .ok()?;
    timeout_probe_passes(noop.exit_code, expiry.exit_code).then_some(path)
}

/// Session-lifetime cache of the `timeout(1)` probe verdict. A `None`
/// verdict is cached too; pool IDLE_TTL expiry re-probes on reconnect.
#[derive(Default)]
pub(crate) struct TimeoutProbeCache(tokio::sync::OnceCell<Option<String>>);

impl TimeoutProbeCache {
    /// Returns the cached verdict, awaiting `probe` only on the first call.
    pub(crate) async fn get_or_probe(
        &self,
        probe: impl Future<Output = Option<String>>,
    ) -> Option<String> {
        self.0.get_or_init(|| probe).await.clone()
    }
}

/// The SSH `exit-signal` name when the remote command ended by a signal
/// WITHOUT sending an `exit-status`; `None` otherwise (an exit status wins —
/// the signal is then informational and stays folded into stderr).
fn signal_without_status(exit_code: Option<u32>, exit_signal: Option<&str>) -> Option<&str> {
    if exit_code.is_none() {
        exit_signal
    } else {
        None
    }
}

/// Build the streaming outcome once the channel loop ended: classify a
/// signal death, fold any signal note into stderr, and default a missing exit
/// status to `u32::MAX`.
fn finish_streaming(
    stdout: String,
    mut stderr: String,
    exit_code: Option<u32>,
    exit_signal: Option<String>,
) -> StreamingOutcome {
    let killed_by_signal =
        signal_without_status(exit_code, exit_signal.as_deref()).map(str::to_owned);
    if let Some(sig) = exit_signal {
        tracing::warn!(signal = %sig, "remote process terminated by signal");
        stderr.push_str(&format!("\n[remote process terminated by signal {sig}]"));
    }
    StreamingOutcome {
        result: RemoteCommandResult {
            stdout,
            stderr,
            exit_code: exit_code.unwrap_or(u32::MAX),
        },
        killed_by_signal,
    }
}

/// Result of [`SshSession::exec_command_streaming_outcome`].
pub(crate) struct StreamingOutcome {
    /// Same value [`SshSession::exec_command_streaming`] returns.
    pub(crate) result: RemoteCommandResult,
    /// SSH signal name (Debug text of `russh::Sig`, e.g. `KILL`) when the
    /// remote ended by a signal with no exit status.
    pub(crate) killed_by_signal: Option<String>,
}

// ── Session wrapper ──────────────────────────────────────────────────

/// An authenticated SSH session. Wraps the russh [`Handle`] so the
/// private handler type does not leak into the public API.
pub(crate) struct SshSession {
    handle: Handle<BootstrapHandler>,
    pub(crate) hostname: String,
    /// Server software string from the SSH identification banner
    /// (the portion after `SSH-2.0-` / `SSH-1.99-`). `None` when the pre-connect
    /// banner peek failed. Used for OS feature detection — never for security.
    server_software: Option<String>,
    /// Lazily-probed remote `timeout(1)` verdict: `Some(path)` when the
    /// remote has a wrapper-compatible binary, `None` when it has not.
    /// Cached for the session's lifetime; pool IDLE_TTL expiry re-probes
    /// naturally on reconnect.
    timeout_probe: TimeoutProbeCache,
}

impl SshSession {
    /// Server software string captured from the SSH identification banner.
    pub(crate) fn server_software(&self) -> Option<&str> {
        self.server_software.as_deref()
    }
    /// Open an SSH channel for the given command and return it before
    /// consuming any output.
    ///
    /// The caller owns the raw [`russh::Channel`] and can call
    /// `.into_stream()` to obtain a bidirectional `ChannelStream` for
    /// byte-level I/O (used by [`crate::ssh_stdio_tunnel::SshStdioTunnel`]).
    pub(crate) async fn open_channel_for_command(
        &self,
        command: &str,
    ) -> Result<russh::Channel<russh::client::Msg>> {
        tracing::trace!(hostname = %self.hostname, command = %redact_for_log(command), "opening SSH channel for command");
        let channel = self.handle.channel_open_session().await.map_err(|e| {
            report!(Error::SshCommand(format!(
                "failed to open session channel: {e}"
            )))
        })?;

        channel
            .exec(true, command)
            .await
            .map_err(|e| report!(Error::SshCommand(format!("failed to execute command: {e}"))))?;

        Ok(channel)
    }

    /// Execute a raw command on the remote host, returning combined stdout + stderr.
    ///
    /// This is a low-level helper that makes no POSIX assumptions about the remote
    /// shell. `timeout: None` now means the default deadline
    /// ([`DEFAULT_COMMAND_TIMEOUT`]) applies — `None` no longer means unbounded.
    pub(crate) async fn exec_raw(
        &self,
        cmd: &str,
        timeout: Option<std::time::Duration>,
    ) -> std::result::Result<String, SshExecError> {
        let result = match self
            .exec_command_with_timeout(cmd, timeout.or(Some(DEFAULT_COMMAND_TIMEOUT)))
            .await
        {
            Ok(result) => result,
            Err(e) if matches!(e.current_context(), Error::SshCommandTimedOut(_)) => {
                return Err(SshExecError::TimedOut);
            }
            Err(e) => return Err(SshExecError::Exec(e.to_string())),
        };
        let mut out = result.stdout;
        out.push_str(&result.stderr);
        Ok(out)
    }

    /// Execute a command and collect stdout/stderr, bounded at
    /// [`DEFAULT_COMMAND_TIMEOUT`]. Use [`Self::exec_command_with_timeout`]
    /// for a caller-chosen deadline.
    pub(crate) async fn exec_command(&self, command: &str) -> Result<RemoteCommandResult> {
        self.exec_command_with_timeout(command, Some(DEFAULT_COMMAND_TIMEOUT))
            .await
    }

    /// Absolute path of the remote `timeout` binary when the wrapper is
    /// usable on this session; `None` disables the wrapper (the in-loop
    /// deadline still bounds every command). Probes at most once per session.
    pub(crate) async fn timeout_wrapper_path(&self) -> Option<String> {
        self.timeout_probe
            .get_or_probe(probe_timeout_path(|command, budget| async move {
                self.exec_command_with_timeout(&command, Some(budget)).await
            }))
            .await
    }

    /// Execute a command with an explicit deadline (`None` = unbounded; only
    /// for callers that provably bound execution themselves).
    pub(crate) async fn exec_command_with_timeout(
        &self,
        command: &str,
        timeout: Option<Duration>,
    ) -> Result<RemoteCommandResult> {
        self.exec_command_streaming(command, None, timeout).await
    }

    /// Execute a command on the remote host, optionally streaming output
    /// lines through `output_tx` in real time.
    ///
    /// `timeout` bounds the whole call — channel setup and the read loop —
    /// with a single fixed deadline. `None` means unbounded; only callers
    /// that provably bound execution themselves (e.g. via an outer timeout)
    /// should pass `None`.
    pub(crate) async fn exec_command_streaming(
        &self,
        command: &str,
        output_tx: Option<&mpsc::Sender<UpdateOutputLine>>,
        timeout: Option<Duration>,
    ) -> Result<RemoteCommandResult> {
        self.exec_command_streaming_outcome(command, output_tx, timeout)
            .await
            .map(|outcome| outcome.result)
    }

    /// Like [`Self::exec_command_streaming`], but also reports the SSH signal
    /// name when the remote ended by a signal without an exit status, so the
    /// `CommandExecutor` layer can surface it as a typed error while the
    /// other `exec_command` callers keep the folded-stderr behaviour.
    pub(crate) async fn exec_command_streaming_outcome(
        &self,
        command: &str,
        output_tx: Option<&mpsc::Sender<UpdateOutputLine>>,
        timeout: Option<Duration>,
    ) -> Result<StreamingOutcome> {
        tracing::trace!(hostname = %self.hostname, command = %redact_for_log(command), "executing SSH command");

        // Fixed instant: the deadline covers the whole command — including
        // channel setup — not each read.
        let deadline = timeout.map(|d| (d, tokio::time::Instant::now() + d));

        let mut channel = setup_bounded(deadline, self.handle.channel_open_session())
            .await?
            .map_err(|e| {
                report!(Error::SshCommand(format!(
                    "failed to open session channel: {e}"
                )))
            })?;

        setup_bounded(deadline, channel.exec(true, command))
            .await?
            .map_err(|e| report!(Error::SshCommand(format!("failed to execute command: {e}"))))?;

        // Close stdin so remote scripts cannot block on `read`.
        setup_bounded(deadline, channel.eof()).await?.map_err(|e| {
            report!(Error::SshCommand(format!(
                "failed to close channel stdin: {e}"
            )))
        })?;

        let mut stdout_buf = LineBuffer::new(OutputStreamType::Stdout, output_tx.cloned());
        let mut stderr_buf = LineBuffer::new(OutputStreamType::Stderr, output_tx.cloned());
        let mut exit_code: Option<u32> = None;
        let mut eof_seen = false;
        let mut exit_signal: Option<String> = None;

        // Build the deadline timer ONCE and reuse it across iterations —
        // recreating a `Sleep` inside `select!` on every message churns the
        // timer wheel (tokio's select! docs call this out). With no timeout
        // the branch is disabled and the placeholder timer is never polled.
        let sleep =
            tokio::time::sleep_until(deadline.map_or_else(tokio::time::Instant::now, |(_, at)| at));
        tokio::pin!(sleep);
        loop {
            let maybe = tokio::select! {
                m = channel.wait() => Some(m),
                () = &mut sleep, if deadline.is_some() => None,
            };
            let Some(msg) = maybe else {
                // Deadline fired. Best-effort close; the server may already be gone.
                if let Err(e) = channel.close().await {
                    tracing::trace!(error = %e, "channel close after deadline failed");
                }
                let dur = deadline.map_or(Duration::ZERO, |(d, _)| d);
                tracing::warn!(timeout = ?dur, "remote command exceeded its deadline; channel closed");
                stdout_buf.flush();
                stderr_buf.flush();
                bail!(Error::SshCommandTimedOut(dur));
            };
            let Some(msg) = msg else { break };
            match msg {
                ChannelMsg::Data { ref data } => {
                    stdout_buf.push(data);
                }
                ChannelMsg::ExtendedData { ref data, ext: 1 } => {
                    stderr_buf.push(data);
                }
                ChannelMsg::ExitStatus { exit_status } => {
                    exit_code = Some(exit_status);
                    if remote_command_finished(eof_seen, exit_code) {
                        break;
                    }
                }
                ChannelMsg::Eof => {
                    eof_seen = true;
                    if remote_command_finished(eof_seen, exit_code) {
                        break;
                    }
                }
                ChannelMsg::ExitSignal { signal_name, .. } => {
                    exit_signal = Some(format!("{signal_name:?}"));
                }
                ChannelMsg::Close => break,
                _ => {}
            }
        }

        stdout_buf.flush();
        stderr_buf.flush();

        Ok(finish_streaming(
            stdout_buf.into_output(),
            stderr_buf.into_output(),
            exit_code,
            exit_signal,
        ))
    }

    /// Execute a command interactively with a PTY on the remote host.
    ///
    /// Allocates a remote PTY via `request_pty`, executes the command, and
    /// returns an [`InteractiveHandle`] with channels for stdin forwarding,
    /// signal delivery, and completion awaiting.
    ///
    /// Unlike [`exec_command_streaming`], stdin is kept open so the remote
    /// process can read user input. Signals are delivered by writing the
    /// corresponding control character to the PTY (e.g., `\x03` for SIGINT).
    #[cfg(feature = "interactive")]
    pub(crate) async fn exec_command_interactive(
        &self,
        command: &str,
        output_tx: &mpsc::Sender<uptrakit_command::UpdateOutputLine>,
        timeout: Option<Duration>,
    ) -> Result<uptrakit_command::executor::InteractiveHandle> {
        use uptrakit_command::executor::InteractiveHandle;

        tracing::debug!(
            hostname = %self.hostname,
            command = %redact_for_log(command),
            "executing interactive SSH command with PTY"
        );

        let mut channel = self.handle.channel_open_session().await.map_err(|e| {
            report!(Error::SshCommand(format!(
                "failed to open session channel: {e}"
            )))
        })?;

        // Request a PTY on the remote side.
        channel
            .request_pty(false, "xterm-256color", 80, 24, 0, 0, &[])
            .await
            .map_err(|e| report!(Error::SshCommand(format!("failed to request PTY: {e}"))))?;

        channel
            .exec(true, command)
            .await
            .map_err(|e| report!(Error::SshCommand(format!("failed to execute command: {e}"))))?;

        // Do NOT call channel.eof() — keep stdin open for forwarding.

        let (stdin_tx, mut stdin_rx) = mpsc::channel::<Vec<u8>>(64);
        let (signal_tx, mut signal_rx) = mpsc::channel::<i32>(8);
        let (attention_tx, attention_rx) = mpsc::channel::<()>(4);
        let output_tx_clone = output_tx.clone();

        let completion = tokio::spawn(async move {
            Self::drive_interactive_ssh_session(
                &mut channel,
                &mut stdin_rx,
                &mut signal_rx,
                &attention_tx,
                &output_tx_clone,
                timeout,
            )
            .await
        });

        Ok(InteractiveHandle {
            // No local child process exists for an SSH-backed session — the
            // command runs on the remote host over the SSH channel, so there
            // is no local pid/pgid to group-kill. `0` is the established
            // sentinel: both `kill_process_group` and `send_signal` in
            // uptrakit-command treat `pid <= 0` as a no-op.
            child_pid: 0,
            stdin_tx,
            signal_tx,
            completion,
            attention_rx,
        })
    }

    /// Drive the interactive SSH session event loop.
    ///
    /// Reads output from the SSH channel, forwards stdin and signals, and
    /// detects attention timeouts (10s of output silence).
    ///
    /// PTY output is coalesced over a short flush interval before being sent
    /// to `output_tx`. This prevents the channel from being flooded by rapid
    /// terminal redraws (e.g. progress bars that use `\r` without `\n`), which
    /// would cause the capacity-bounded channel to drop chunks.
    #[cfg(feature = "interactive")]
    async fn drive_interactive_ssh_session(
        channel: &mut russh::Channel<russh::client::Msg>,
        stdin_rx: &mut mpsc::Receiver<Vec<u8>>,
        signal_rx: &mut mpsc::Receiver<i32>,
        attention_tx: &mpsc::Sender<()>,
        output_tx: &mpsc::Sender<uptrakit_command::UpdateOutputLine>,
        timeout: Option<Duration>,
    ) -> uptrakit_command::Result<uptrakit_command::CommandOutput> {
        use rootcause::prelude::*;
        use uptrakit_command::CommandError;

        const ATTENTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
        /// Flush interval for coalescing rapid PTY output chunks.
        ///
        /// PTY sessions (especially PHS update scripts) emit many tiny data
        /// chunks per second when drawing progress bars with `\r`. Sending each
        /// chunk individually would saturate the capacity-bounded output channel.
        /// Coalescing over 50 ms (20 Hz) reduces message rate dramatically while
        /// keeping the UI refresh rate imperceptible to a human operator.
        const PTY_FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

        let mut state = InteractiveSessionState::new();

        // Periodic flush timer. The first tick fires immediately but is a no-op
        // since both pending buffers are empty at loop start.
        let mut flush_interval = tokio::time::interval(PTY_FLUSH_INTERVAL);
        flush_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        // Overall-budget backstop. Resolves once the update's total timeout
        // elapses (or never, when `timeout` is `None`). Created once and pinned
        // so its deadline is fixed across loop iterations.
        let deadline = interactive_deadline(timeout);
        tokio::pin!(deadline);

        loop {
            let attention_sleep = if state.attention_sent {
                tokio::time::sleep(std::time::Duration::from_secs(3600))
            } else {
                let elapsed = state.last_output_time.elapsed();
                if elapsed >= ATTENTION_TIMEOUT {
                    tokio::time::sleep(std::time::Duration::ZERO)
                } else {
                    tokio::time::sleep(ATTENTION_TIMEOUT - elapsed)
                }
            };

            tokio::select! {
                biased;

                msg = channel.wait() => {
                    match msg {
                        Some(ChannelMsg::Data { ref data }) => {
                            state.handle_channel_data(data, OutputStreamType::Stdout, output_tx);
                        }
                        Some(ChannelMsg::ExtendedData { ref data, ext: 1 }) => {
                            state.handle_channel_data(data, OutputStreamType::Stderr, output_tx);
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => {
                            state.exit_code = Some(exit_status);
                            if state.eof_received { break; }
                        }
                        Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                            state.exit_signal = Some(format!("{signal_name:?}"));
                            if state.eof_received { break; }
                        }
                        Some(ChannelMsg::Eof | ChannelMsg::Close) => {
                            state.eof_received = true;
                            if state.remote_ended() { break; }
                        }
                        Some(_) => {}
                        None => break,
                    }
                }

                Some(data) = stdin_rx.recv() => {
                    if channel.data(&data[..]).await.is_err() {
                        tracing::warn!("failed to write stdin to SSH channel");
                    }
                }

                Some(sig) = signal_rx.recv() => {
                    if let Some(ch) = translate_signal_to_control_char(sig)
                        && channel.data(&[ch][..]).await.is_err()
                    {
                        tracing::warn!("failed to write signal character to SSH channel");
                    }
                }

                _ = flush_interval.tick() => {
                    state.flush_pending_output(output_tx, "coalesced ");
                }

                _ = attention_sleep => {
                    if !state.attention_sent {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "best-effort attention signal; receiver drop or full channel both indicate the consumer no longer needs the heads-up"
                        )]
                        let _ = attention_tx.try_send(());
                        state.attention_sent = true;
                    }
                }

                () = &mut deadline => {
                    tracing::warn!(timeout = ?timeout, "interactive SSH update exceeded its timeout");
                    match terminate_on_deadline(
                        channel,
                        &mut state,
                        output_tx,
                        INTERACTIVE_SIGINT_GRACE,
                    )
                    .await?
                    {}
                }
            }
        }

        // Flush any remaining buffered output before returning so the last line
        // (e.g. "Done." without a trailing newline) is visible in the UI.
        state.flush_pending_output(output_tx, "final ");

        // A signal death carries no exit status, so it must be reported before
        // the missing-status default below can turn it into a success.
        if let Some(signal) = signal_without_status(state.exit_code, state.exit_signal.as_deref()) {
            tracing::warn!(signal, "remote interactive process terminated by signal");
            bail!(CommandError::KilledBySignal(
                crate::ssh_executor::ssh_signal_number(signal)
            ));
        }

        // When the remote side closed the channel cleanly (Eof/Close) without
        // sending an ExitStatus or an ExitSignal — which happens on some PTY
        // sessions over OpenSSH (e.g. Proxmox VE) due to a race between Eof and
        // ExitStatus — treat the exit code as 0 (success) rather than u32::MAX → -1 (failure).
        let code = state
            .exit_code
            .unwrap_or(if state.eof_received { 0 } else { u32::MAX });
        let code_i32 = i32::try_from(code).unwrap_or(-1);

        if code_i32 != 0 {
            bail!(CommandError::CommandFailed(code_i32));
        }

        Ok(uptrakit_command::CommandOutput {
            output: state.accumulated_output,
            exit_code: code_i32,
        })
    }

    /// Upload `data` bytes to `remote_path` via an SFTP subsystem channel.
    pub(crate) async fn sftp_put(
        &self,
        remote_path: &str,
        data: &[u8],
    ) -> std::result::Result<(), SshExecError> {
        use russh_sftp::client::SftpSession;
        use tokio::io::AsyncWriteExt as _;

        let channel = self
            .handle
            .channel_open_session()
            .await
            .map_err(|e| SshExecError::Exec(format!("SFTP channel open failed: {e}")))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| SshExecError::Exec(format!("SFTP subsystem request failed: {e}")))?;
        let sftp = SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| SshExecError::Exec(format!("SFTP session init failed: {e}")))?;

        let mut file = sftp
            .create(remote_path)
            .await
            .map_err(|e| SshExecError::Exec(format!("SFTP create '{remote_path}' failed: {e}")))?;
        file.write_all(data).await.map_err(|e| {
            SshExecError::Exec(format!("SFTP write to '{remote_path}' failed: {e}"))
        })?;
        file.shutdown()
            .await
            .map_err(|e| SshExecError::Exec(format!("SFTP flush '{remote_path}' failed: {e}")))?;

        Ok(())
    }

    /// Delete `remote_path` via an SFTP subsystem channel.
    pub(crate) async fn sftp_remove(
        &self,
        remote_path: &str,
    ) -> std::result::Result<(), SshExecError> {
        use russh_sftp::client::SftpSession;

        let channel = self
            .handle
            .channel_open_session()
            .await
            .map_err(|e| SshExecError::Exec(format!("SFTP channel open failed: {e}")))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| SshExecError::Exec(format!("SFTP subsystem request failed: {e}")))?;
        let sftp = SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| SshExecError::Exec(format!("SFTP session init failed: {e}")))?;

        sftp.remove_file(remote_path)
            .await
            .map_err(|e| SshExecError::Exec(format!("SFTP remove '{remote_path}' failed: {e}")))?;

        Ok(())
    }

    /// Disconnect the SSH session.
    pub(crate) async fn disconnect(self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort disconnect on shutdown path; failures here cannot be acted upon and the connection will be closed regardless"
        )]
        let _ = self
            .handle
            .disconnect(Disconnect::ByApplication, "bootstrap complete", "en")
            .await;
    }

    /// Disconnect an [`SshSession`] held behind an [`Arc`].
    ///
    /// Attempts to unwrap the `Arc` and disconnect. If the `Arc` still has
    /// other strong owners at call time (which is a programming error — all
    /// clones should have been dropped before disconnecting), the disconnect
    /// is skipped and a warning is logged so the bug is visible without
    /// panicking.
    pub(crate) async fn disconnect_shared(this: Arc<Self>) {
        match Arc::try_unwrap(this) {
            Ok(session) => session.disconnect().await,
            Err(_) => {
                tracing::warn!(
                    "SshSession::disconnect_shared called with multiple Arc owners; \
                     skipping disconnect — this is a programming error"
                );
            }
        }
    }
}

// ── Interactive session helpers ──────────────────────────────────────

/// Future that resolves once the interactive update's overall budget elapses.
/// `None` means no deadline (resolves never).
#[cfg(feature = "interactive")]
async fn interactive_deadline(timeout: Option<Duration>) {
    match timeout {
        Some(dur) => tokio::time::sleep(dur).await,
        None => std::future::pending::<()>().await,
    }
}

/// Drain window after sending `\x03` on deadline expiry: long enough for a
/// SIGINT-honouring remote to exit and deliver its status, short enough not to
/// stall the already-failed update noticeably. It bounds the interrupt write
/// as well as the drain.
#[cfg(feature = "interactive")]
const INTERACTIVE_SIGINT_GRACE: Duration = Duration::from_secs(5);

/// Bound for each of the last two ladder steps, the KILL request and the
/// channel close. Both only queue a message on the SSH session, so they stall
/// only when the connection itself is stuck.
#[cfg(feature = "interactive")]
const INTERACTIVE_CLOSE_GRACE: Duration = Duration::from_secs(1);

/// The four channel operations the deadline termination ladder needs.
///
/// Exists so [`terminate_on_deadline`] can be exercised with a scripted fake
/// instead of a live SSH server; production uses the
/// `russh::Channel<russh::client::Msg>` implementation.
#[cfg(feature = "interactive")]
#[async_trait::async_trait]
trait DeadlineChannel: Send {
    /// Write raw bytes to the remote PTY.
    async fn send_bytes(&mut self, bytes: &[u8]) -> std::result::Result<(), russh::Error>;
    /// Wait for the next channel message; `None` once the channel is closed.
    async fn next_msg(&mut self) -> Option<ChannelMsg>;
    /// Send an SSH "signal" channel request.
    async fn send_signal(&mut self, sig: russh::Sig) -> std::result::Result<(), russh::Error>;
    /// Close the channel, which makes sshd hang up the remote PTY.
    async fn close_channel(&mut self) -> std::result::Result<(), russh::Error>;
}

#[cfg(feature = "interactive")]
#[async_trait::async_trait]
impl DeadlineChannel for russh::Channel<russh::client::Msg> {
    async fn send_bytes(&mut self, bytes: &[u8]) -> std::result::Result<(), russh::Error> {
        self.data(bytes).await
    }

    async fn next_msg(&mut self) -> Option<ChannelMsg> {
        self.wait().await
    }

    async fn send_signal(&mut self, sig: russh::Sig) -> std::result::Result<(), russh::Error> {
        self.signal(sig).await
    }

    async fn close_channel(&mut self) -> std::result::Result<(), russh::Error> {
        self.close().await
    }
}

/// Best-effort remote termination ladder run when an interactive session
/// exceeds its overall budget. Always fails with
/// [`uptrakit_command::CommandError::TimedOut`] (hence the uninhabited `Ok`).
///
/// Generic over [`DeadlineChannel`] so the ladder is testable without a live
/// SSH server. `grace` bounds the interrupt write plus the drain together.
#[cfg(feature = "interactive")]
async fn terminate_on_deadline<C: DeadlineChannel>(
    channel: &mut C,
    state: &mut InteractiveSessionState,
    output_tx: &mpsc::Sender<uptrakit_command::UpdateOutputLine>,
    grace: Duration,
) -> uptrakit_command::Result<std::convert::Infallible> {
    use uptrakit_command::CommandError;

    // Ladder: \x03 through the PTY line discipline (SIGINT to the remote
    // foreground group), a bounded drain that keeps forwarding output, then
    // the SSH "signal" message. sshd sends that signal as the login user, so
    // it can end an unprivileged session but not the root processes of a sudo
    // session, and servers without "signal" support ignore it. The channel
    // close comes last: sshd hangs up the PTY, and the kernel sends SIGHUP to
    // the session without a permission check. That is the step that also
    // reaches privileged sessions. The close must be explicit, because dropping
    // a `russh::Channel` sends nothing to the server.
    let drained = tokio::time::timeout(grace, async {
        // Inside the bound: a write blocked on remote window space must not
        // keep the deadline from reporting.
        if channel.send_bytes(&[0x03u8][..]).await.is_err() {
            tracing::warn!("failed to send interrupt to remote PTY");
        }
        loop {
            let msg = channel.next_msg().await;
            match &msg {
                Some(ChannelMsg::Data { data }) => {
                    state.handle_channel_data(data, OutputStreamType::Stdout, output_tx);
                }
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    state.handle_channel_data(data, OutputStreamType::Stderr, output_tx);
                }
                _ => {}
            }
            if sigint_drain_finished(msg.as_ref()) {
                break;
            }
        }
    })
    .await
    .is_ok();
    // Best effort: the server may not support the request, and the channel may
    // already be gone.
    if !drained {
        match tokio::time::timeout(
            INTERACTIVE_CLOSE_GRACE,
            channel.send_signal(russh::Sig::KILL),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::debug!(error = %err, "SSH kill signal not delivered"),
            Err(_) => tracing::debug!("SSH kill signal stalled; not delivered"),
        }
    }
    match tokio::time::timeout(INTERACTIVE_CLOSE_GRACE, channel.close_channel()).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => tracing::debug!(error = %err, "SSH channel close not delivered"),
        Err(_) => tracing::warn!("SSH channel close stalled; the remote session may keep running"),
    }
    state.flush_pending_output(output_tx, "final ");
    // The deadline is the cause, also when the remote exited during the drain
    // (e.g. 130 after SIGINT).
    bail!(CommandError::TimedOut)
}

/// Mutable state for the interactive SSH session event loop.
///
/// Extracted from [`SshSession::drive_interactive_ssh_session`] to reduce
/// cyclomatic complexity. Groups accumulated output, truncation tracking,
/// pending coalesced buffers, and attention-timeout bookkeeping.
#[cfg(feature = "interactive")]
struct InteractiveSessionState {
    accumulated_output: String,
    truncated: bool,
    exit_code: Option<u32>,
    /// Debug text of the `russh::Sig` from an SSH `exit-signal` message.
    exit_signal: Option<String>,
    eof_received: bool,
    last_output_time: tokio::time::Instant,
    attention_sent: bool,
    /// Pending buffer for coalesced stdout PTY output.
    pending_stdout: String,
    /// Pending buffer for coalesced stderr PTY output.
    pending_stderr: String,
}

#[cfg(feature = "interactive")]
impl InteractiveSessionState {
    /// Maximum accumulated output size (10 MB) to prevent OOM from runaway commands.
    const MAX_OUTPUT: usize = 10 * 1024 * 1024;
    const TRUNCATION_MARKER: &str = "\n... [output truncated at 10 MB] ...\n";
    /// Size threshold for immediate flush: prevent unbounded buffer growth
    /// when output is continuous without any event-loop lull.
    const PTY_FLUSH_SIZE_THRESHOLD: usize = 64 * 1024;
    /// Largest piece of remote output handled at once.
    ///
    /// russh joins data that waits in the channel queue, so one message can be
    /// as large as the receive window (2 MiB). The controller closes a
    /// connection that sends a WebSocket message over 1 MiB, so output must be
    /// split before it reaches the pending buffers.
    const MAX_DATA_PIECE: usize = 32 * 1024;

    fn new() -> Self {
        Self {
            accumulated_output: String::new(),
            truncated: false,
            exit_code: None,
            exit_signal: None,
            eof_received: false,
            last_output_time: tokio::time::Instant::now(),
            attention_sent: false,
            pending_stdout: String::new(),
            pending_stderr: String::new(),
        }
    }

    /// `true` once the remote reported how the command ended.
    fn remote_ended(&self) -> bool {
        self.exit_code.is_some() || self.exit_signal.is_some()
    }

    /// Handle incoming channel data (stdout or stderr).
    ///
    /// Resets the attention timer and processes the data in pieces of at most
    /// [`Self::MAX_DATA_PIECE`] bytes.
    fn handle_channel_data(
        &mut self,
        data: &[u8],
        stream: OutputStreamType,
        output_tx: &mpsc::Sender<uptrakit_command::UpdateOutputLine>,
    ) {
        self.last_output_time = tokio::time::Instant::now();
        self.attention_sent = false;

        let text = String::from_utf8_lossy(data);
        let mut rest: &str = &text;
        while !rest.is_empty() {
            let (piece, tail) = rest.split_at(rest.floor_char_boundary(Self::MAX_DATA_PIECE));
            self.handle_text_piece(piece, stream, output_tx);
            rest = tail;
        }
    }

    /// Accumulate one piece of output (with truncation) and append it to the
    /// coalesced pending buffer.
    ///
    /// If the pending buffer reaches [`Self::PTY_FLUSH_SIZE_THRESHOLD`],
    /// flushes it immediately via a non-blocking send to prevent unbounded
    /// memory growth.
    fn handle_text_piece(
        &mut self,
        text: &str,
        stream: OutputStreamType,
        output_tx: &mpsc::Sender<uptrakit_command::UpdateOutputLine>,
    ) {
        // Accumulate for total output (with truncation guard).
        if !self.truncated {
            if self.accumulated_output.len() + text.len() > Self::MAX_OUTPUT {
                self.accumulated_output.push_str(Self::TRUNCATION_MARKER);
                self.truncated = true;
            } else {
                self.accumulated_output.push_str(text);
            }
        }

        // Accumulate for coalesced flush. The flush_interval tick drains the
        // buffer every PTY_FLUSH_INTERVAL. If the buffer exceeds the size
        // threshold (continuous high-throughput output), flush now.
        let pending = match stream {
            OutputStreamType::Stdout => &mut self.pending_stdout,
            OutputStreamType::Stderr => &mut self.pending_stderr,
            _ => {
                tracing::warn!(?stream, "unexpected output stream type; treating as stdout");
                &mut self.pending_stdout
            }
        };
        pending.push_str(text);

        if pending.len() >= Self::PTY_FLUSH_SIZE_THRESHOLD
            && output_tx
                .try_send(uptrakit_command::UpdateOutputLine {
                    text: std::mem::take(pending),
                    stream,
                })
                .is_err()
        {
            tracing::debug!(?stream, "SSH output channel full; dropping chunk");
        }
    }

    /// Flush any remaining coalesced stdout/stderr to the output channel.
    ///
    /// The `context` parameter is included in the debug log message to
    /// distinguish between periodic flushes and the final flush (e.g.
    /// `"coalesced "` vs `"final "`).
    fn flush_pending_output(
        &mut self,
        output_tx: &mpsc::Sender<uptrakit_command::UpdateOutputLine>,
        context: &str,
    ) {
        for (pending, stream) in [
            (&mut self.pending_stdout, OutputStreamType::Stdout),
            (&mut self.pending_stderr, OutputStreamType::Stderr),
        ] {
            if !pending.is_empty()
                && output_tx
                    .try_send(uptrakit_command::UpdateOutputLine {
                        text: std::mem::take(pending),
                        stream,
                    })
                    .is_err()
            {
                tracing::debug!(?stream, "SSH output channel full; dropping {context}chunk");
            }
        }
    }
}

/// Translate a Unix signal number to the corresponding PTY control character.
///
/// Returns `None` for unsupported signals (with a warning logged).
#[cfg(feature = "interactive")]
fn translate_signal_to_control_char(signal: i32) -> Option<u8> {
    match signal {
        2 => Some(b'\x03'),  // SIGINT  -> Ctrl+C
        3 => Some(b'\x1c'),  // SIGQUIT -> Ctrl+backslash
        28 => Some(b'\x1a'), // SIGTSTP -> Ctrl+Z (signal 20 on Linux, 28 kept for safety)
        _ => {
            tracing::warn!(signal, "unsupported signal for SSH PTY");
            None
        }
    }
}

// ── Public API ───────────────────────────────────────────────────────

/// Connect and authenticate to an SSH server.
///
/// Returns the session wrapper and the observed host key fingerprint.
pub(crate) async fn connect_and_authenticate(
    config: &SshConnectionConfig,
    username: &str,
    auth: &AuthMethod<'_>,
    expected_fingerprint: Option<&str>,
) -> Result<(SshSession, String)> {
    tracing::debug!(hostname = %config.hostname, port = config.port, "connecting to SSH host");
    let observed_fingerprint = Arc::new(Mutex::new(None));

    // Best-effort peek of the SSH identification banner. Used downstream by
    // `detect_host_os` for fast RouterOS detection. Failure is non-fatal —
    // the post-auth shell probe handles unknown servers.
    let server_software =
        peek_ssh_server_id(&config.hostname, config.port, BANNER_PEEK_TIMEOUT).await;
    if let Some(ref software) = server_software {
        tracing::debug!(
            hostname = %config.hostname,
            server_software = %software,
            "peeked SSH server identification banner",
        );
    }

    let handler = BootstrapHandler {
        expected_fingerprint: expected_fingerprint.map(String::from),
        observed_fingerprint: Arc::clone(&observed_fingerprint),
        hostname: config.hostname.clone(),
    };

    let ssh_config = Arc::new(build_ssh_client_config());
    let addr = format!("{}:{}", config.hostname, config.port);

    #[expect(
        clippy::map_err_ignore,
        reason = "tokio Elapsed carries no contextual information beyond the timeout duration already reported"
    )]
    let mut handle = tokio::time::timeout(
        config.connect_timeout,
        client::connect(ssh_config, &addr, handler),
    )
    .await
    .map_err(|_| {
        report!(Error::SshConnection(format!(
            "connection to {addr} timed out after {:?}",
            config.connect_timeout,
        )))
    })?
    .map_err(|e| {
        report!(Error::SshConnection(format!(
            "failed to connect to {addr}: {e}"
        )))
    })?;

    // Check if host key was accepted.
    let fp = observed_fingerprint.lock().await.clone().ok_or_else(|| {
        if let Some(expected) = expected_fingerprint {
            report!(Error::HostKeyMismatch {
                expected: expected.to_string(),
                observed: "(server key rejected)".to_string(),
            })
        } else {
            report!(Error::SshConnection(
                "host key verification failed".to_string()
            ))
        }
    })?;

    // Authenticate.
    match auth {
        AuthMethod::Password(password) => {
            authenticate_password_or_kbi(&mut handle, username, password).await?;
        }
        AuthMethod::PrivateKey(pem) => {
            let private_key = Arc::new(keys::decode_secret_key(pem, None).map_err(|e| {
                report!(Error::SshAuth(format!("failed to decode private key: {e}")))
            })?);
            let hash_algs = rsa_hash_alg_candidates_for(&handle, private_key.algorithm()).await;
            let mut success = false;
            for hash_alg in hash_algs {
                let key_with_alg = PrivateKeyWithHashAlg::new(Arc::clone(&private_key), hash_alg);
                let auth_result = handle
                    .authenticate_publickey(username.to_string(), key_with_alg)
                    .await
                    .map_err(|e| {
                        report!(Error::SshAuth(format!(
                            "public key authentication failed: {e}"
                        )))
                    })?;
                if auth_result.success() {
                    success = true;
                    break;
                }
                if let AuthResult::Failure {
                    ref remaining_methods,
                    ..
                } = auth_result
                {
                    tracing::debug!(
                        ?remaining_methods,
                        "public key probe rejected; trying next hash algorithm if any",
                    );
                }
            }
            if !success {
                bail!(Error::SshAuth(format!(
                    "authentication failed for user '{username}'"
                )));
            }
        }
        AuthMethod::Agent => {
            authenticate_with_agent(&mut handle, username).await?;
        }
    }

    Ok((
        SshSession {
            handle,
            hostname: config.hostname.clone(),
            server_software,
            timeout_probe: TimeoutProbeCache::default(),
        },
        fp,
    ))
}

// ── Internal helpers ─────────────────────────────────────────────────

/// Authenticate using a username + password pair.
///
/// SSH defines two distinct auth methods that take a password:
/// - `password` — single round, password-in-the-request
/// - `keyboard-interactive` — challenge/response (the server may send any
///   number of prompts)
///
/// Most servers accept both; some (notably MikroTik RouterOS) only accept
/// `keyboard-interactive`. To avoid burning a server-side failed-auth counter
/// on a method the server will reject anyway, we first call
/// [`Handle::authenticate_none`] to discover the methods the server is willing
/// to accept, then dispatch to the right one. Mirrors OpenSSH client behavior.
async fn authenticate_password_or_kbi<H: client::Handler>(
    handle: &mut Handle<H>,
    username: &str,
    password: &str,
) -> Result<()> {
    // `authenticate_none` does NOT consume a failed-auth counter on most
    // servers — it is the standard method-discovery probe used by OpenSSH.
    let none_result = handle
        .authenticate_none(username.to_string())
        .await
        .map_err(|e| {
            report!(Error::SshAuth(format!(
                "ssh method-discovery probe failed: {e}"
            )))
        })?;

    let methods = match none_result {
        AuthResult::Success => {
            // Server accepts auth without credentials — odd but legal.
            return Ok(());
        }
        AuthResult::Failure {
            remaining_methods, ..
        } => remaining_methods,
    };
    tracing::debug!(
        ?methods,
        "ssh method-discovery probe complete; server-accepted methods",
    );

    let supports_password = methods.contains(&MethodKind::Password);
    let supports_kbi = methods.contains(&MethodKind::KeyboardInteractive);

    if !supports_password && !supports_kbi {
        bail!(Error::SshAuth(format!(
            "server does not accept password-based authentication for user '{username}' \
             (advertised methods: {methods:?})"
        )));
    }

    if supports_password {
        let result = handle
            .authenticate_password(username.to_string(), password.to_string())
            .await
            .map_err(|e| {
                report!(Error::SshAuth(format!(
                    "password authentication failed: {e}"
                )))
            })?;
        if result.success() {
            return Ok(());
        }
        if let AuthResult::Failure {
            ref remaining_methods,
            ..
        } = result
        {
            tracing::debug!(
                ?remaining_methods,
                "password auth rejected; checking for keyboard-interactive fallback",
            );
            if !remaining_methods.contains(&MethodKind::KeyboardInteractive) {
                bail!(Error::SshAuth(format!(
                    "authentication failed for user '{username}'"
                )));
            }
        }
        // Fall through to keyboard-interactive below.
    }

    authenticate_keyboard_interactive(handle, username, password).await
}

/// Authenticate using the SSH `keyboard-interactive` method, responding to
/// every server prompt with `password`.
///
/// Used as a fallback when the server (notably MikroTik RouterOS) rejects the
/// raw `password` auth method but accepts `keyboard-interactive` for password
/// logins, mirroring OpenSSH client behavior.
///
/// To avoid silently echoing the user's password into a "new password" or OTP
/// prompt, the helper bails if any prompt does not match
/// [`is_password_prompt`].
async fn authenticate_keyboard_interactive<H: client::Handler>(
    handle: &mut Handle<H>,
    username: &str,
    password: &str,
) -> Result<()> {
    let mut response = handle
        .authenticate_keyboard_interactive_start(username.to_string(), None)
        .await
        .map_err(|e| {
            report!(Error::SshAuth(format!(
                "keyboard-interactive auth failed: {e}"
            )))
        })?;
    loop {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(()),
            KeyboardInteractiveAuthResponse::Failure { .. } => {
                bail!(Error::SshAuth(format!(
                    "authentication failed for user '{username}'"
                )));
            }
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                if !prompts.iter().all(|p| is_password_prompt(&p.prompt)) {
                    let raw: Vec<&String> = prompts.iter().map(|p| &p.prompt).collect();
                    bail!(Error::SshAuth(format!(
                        "keyboard-interactive server requested non-password prompt(s) ({raw:?}); \
                         interactive bootstrap is not supported"
                    )));
                }
                let responses: Vec<String> = prompts.iter().map(|_| password.to_string()).collect();
                response = handle
                    .authenticate_keyboard_interactive_respond(responses)
                    .await
                    .map_err(|e| {
                        report!(Error::SshAuth(format!(
                            "keyboard-interactive auth response failed: {e}"
                        )))
                    })?;
            }
        }
    }
}

/// True for prompts that look like a current-password prompt.
///
/// Mirrors OpenSSH's heuristic: matches `password` (case-insensitive) with an
/// optional trailing colon and surrounding whitespace. Rejects `new password`,
/// `verify password`, OTP and security-question prompts so the caller does not
/// silently send the user's existing password into an unrelated prompt.
fn is_password_prompt(prompt: &str) -> bool {
    let trimmed = prompt.trim().trim_end_matches(':').trim();
    trimmed.eq_ignore_ascii_case("password")
}

/// Authenticate using keys from the local SSH agent.
///
/// Connects to the agent via `SSH_AUTH_SOCK`, enumerates identities, and tries
/// each key until one succeeds or all are exhausted.
async fn authenticate_with_agent<H: client::Handler>(
    handle: &mut Handle<H>,
    username: &str,
) -> Result<()> {
    let mut agent = AgentClient::connect_env().await.map_err(|e| {
        report!(Error::SshAuth(format!(
            "failed to connect to SSH agent: {e}"
        )))
    })?;

    let identities = agent.request_identities().await.map_err(|e| {
        report!(Error::SshAuth(format!(
            "failed to list SSH agent identities: {e}"
        )))
    })?;

    if identities.is_empty() {
        bail!(Error::SshAuth("SSH agent has no keys loaded".to_string()));
    }

    for key in &identities {
        let pub_key = key.public_key().into_owned();
        let hash_algs = rsa_hash_alg_candidates_for(handle, pub_key.algorithm()).await;

        let mut accepted = false;
        for hash_alg in hash_algs {
            let result = handle
                .authenticate_publickey_with(
                    username.to_string(),
                    pub_key.clone(),
                    hash_alg,
                    &mut agent,
                )
                .await
                .map_err(|e| report!(Error::SshAuth(format!("SSH agent signing failed: {e}"))))?;

            if result.success() {
                accepted = true;
                break;
            }
            if let AuthResult::Failure {
                ref remaining_methods,
                ..
            } = result
            {
                tracing::debug!(
                    ?remaining_methods,
                    "agent key probe rejected; trying next hash algorithm if any",
                );
            }
        }

        if accepted {
            return Ok(());
        }
    }

    bail!(Error::SshAuth(format!(
        "none of the {} SSH agent key(s) were accepted for user '{username}'",
        identities.len()
    )));
}

/// Decide which RSA hash algorithms to try, preferring `server-sig-algs` when
/// the server advertises it via `EXT_INFO`.
///
/// - For non-RSA keys (Ed25519, ECDSA), hash algorithm selection is irrelevant
///   so we return a single `None` entry without polling for the extension.
/// - For RSA keys, we ask russh's [`Handle::best_supported_rsa_hash`] which
///   returns the strongest hash algorithm the server advertised. We use only
///   that algorithm — matching OpenSSH client behavior.
/// - When the server does not advertise `server-sig-algs` (older or
///   intentionally minimal servers), we fall back to a candidate list of
///   `[Some(SHA-256), Some(SHA-512), None]`. SHA-256 is RFC 8332 mandatory
///   and accepted by every modern server; SHA-512 is optional. Trying SHA-512
///   first is what triggered the original RouterOS bug, so SHA-256 leads.
async fn rsa_hash_alg_candidates_for<H: client::Handler>(
    handle: &Handle<H>,
    algorithm: Algorithm,
) -> Vec<Option<HashAlg>> {
    if !matches!(algorithm, Algorithm::Rsa { .. }) {
        return vec![None];
    }

    match handle.best_supported_rsa_hash().await {
        Ok(Some(alg)) => {
            tracing::debug!(?alg, "using server-advertised RSA hash algorithm");
            vec![alg]
        }
        Ok(None) => {
            tracing::debug!(
                "server advertised server-sig-algs without rsa-sha2-* — using legacy ssh-rsa",
            );
            vec![None]
        }
        Err(e) => {
            tracing::debug!(
                error = %e,
                "server did not provide server-sig-algs; falling back to candidate list",
            );
            vec![Some(HashAlg::Sha256), Some(HashAlg::Sha512), None]
        }
    }
}

/// Compute the SHA-256 fingerprint of an SSH public key in `SHA256:...` format.
fn compute_fingerprint(key: &russh::keys::ssh_key::PublicKey) -> String {
    format!("{}", key.fingerprint(russh::keys::ssh_key::HashAlg::Sha256))
}

/// Peek at the server's SSH identification string (e.g. `"ROSSSH"`,
/// `"OpenSSH_10.0p2 Debian-7+deb13u2"`, `"dropbear"`).
///
/// Returns the software portion after the `SSH-2.0-` / `SSH-1.99-` prefix, or
/// `None` if the peek fails (timeout, refused, malformed banner). Best-effort
/// only — callers fall back to a post-auth shell probe.
///
/// This opens a SECOND TCP connection to the host (russh creates its own when
/// `connect()` is called). Acceptable because bootstrap is rare and single-host.
/// The banner is read over an unauthenticated channel and is therefore used
/// only for feature detection, never security decisions.
async fn peek_ssh_server_id(hostname: &str, port: u16, timeout: Duration) -> Option<String> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

    let stream = tokio::time::timeout(timeout, tokio::net::TcpStream::connect((hostname, port)))
        .await
        .ok()?
        .ok()?;
    // RFC 4253 §4.2 caps the SSH identification string at 255 bytes including CRLF.
    let mut reader = BufReader::new(stream).take(255);
    let mut line = String::new();
    tokio::time::timeout(timeout, reader.read_line(&mut line))
        .await
        .ok()?
        .ok()?;
    let trimmed = line.trim_end_matches(['\r', '\n']);
    trimmed
        .strip_prefix("SSH-2.0-")
        .or_else(|| trimmed.strip_prefix("SSH-1.99-"))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::client::Handler;

    #[test]
    fn finish_streaming_table() {
        // (exit code, signal, expected killed_by_signal, expected exit code, stderr)
        let cases = [
            (
                None,
                Some("KILL"),
                Some("KILL"),
                u32::MAX,
                "err\n[remote process terminated by signal KILL]",
            ),
            (
                Some(0),
                Some("TERM"),
                None,
                0,
                "err\n[remote process terminated by signal TERM]",
            ),
            (Some(3), None, None, 3, "err"),
        ];
        for (code, signal, killed, want_code, want_stderr) in cases {
            let out = finish_streaming(
                "out".to_owned(),
                "err".to_owned(),
                code,
                signal.map(str::to_owned),
            );
            assert_eq!(
                out.killed_by_signal.as_deref(),
                killed,
                "code={code:?} signal={signal:?}"
            );
            assert_eq!(out.result.exit_code, want_code, "code={code:?}");
            assert_eq!(out.result.stderr, want_stderr, "code={code:?}");
            assert_eq!(out.result.stdout, "out", "code={code:?}");
        }
    }

    #[test]
    fn signal_without_status_requires_missing_exit_status() {
        let cases = [
            (None, Some("KILL"), Some("KILL")),
            (Some(0), Some("KILL"), None),
            (Some(137), None, None),
            (None, None, None),
        ];
        for (code, signal, expected) in cases {
            assert_eq!(
                signal_without_status(code, signal),
                expected,
                "code={code:?} signal={signal:?}"
            );
        }
    }

    /// The exact shape `pve_setup::prove_token_on_node` builds: the live PVE
    /// token would otherwise be traced verbatim by `exec_command_streaming`.
    #[test]
    fn redact_for_log_masks_authorization_header_value() {
        let secret = "uptrakit@pve!tenant-3f2b=9d1c-SECRET-VALUE";
        let command = format!(
            "curl -sk -o /dev/null -w '%{{http_code}}' \
             -H 'Authorization: PVEAPIToken={secret}' \
             https://localhost:8006/api2/json/version"
        );

        let redacted = redact_for_log(&command);

        assert!(
            !redacted.contains(secret),
            "token must not survive redaction: {redacted}"
        );
        assert!(
            !redacted.contains("PVEAPIToken="),
            "the whole header value is masked, not just the token tail: {redacted}"
        );
        assert!(
            redacted.contains("-H 'Authorization: <redacted>' "),
            "the header argument stays structurally intact: {redacted}"
        );
        assert!(
            redacted.contains("https://localhost:8006/api2/json/version"),
            "text after the header is preserved: {redacted}"
        );
    }

    #[test]
    fn redact_for_log_leaves_ordinary_commands_untouched() {
        let command = "pveum user token list 'uptrakit@pve' --output-format json 2>&1";

        let redacted = redact_for_log(command);

        assert_eq!(redacted, command);
        assert!(
            matches!(redacted, std::borrow::Cow::Borrowed(_)),
            "a command with no sensitive header is not reallocated"
        );
    }

    #[test]
    fn redact_for_log_masks_every_header_and_survives_an_unterminated_value() {
        // Mixed case (headers are case-insensitive), two occurrences, and a
        // trailing header with no closing quote — the failure mode where a
        // naive "mask up to the next quote" pass would emit the secret.
        let command =
            "sh -c \"curl -H 'authorization: Bearer AAA' host; curl -H \"Authorization: Bearer BBB";

        let redacted = redact_for_log(command);

        assert!(!redacted.contains("AAA"), "first secret leaked: {redacted}");
        assert!(
            !redacted.contains("BBB"),
            "second secret leaked: {redacted}"
        );
        assert_eq!(
            redacted.matches("<redacted>").count(),
            2,
            "both headers are masked: {redacted}"
        );
    }

    #[tokio::test]
    async fn handler_tofu_accepts() {
        let observed = Arc::new(Mutex::new(None));
        let mut handler = BootstrapHandler {
            expected_fingerprint: None,
            observed_fingerprint: Arc::clone(&observed),
            hostname: "test-host".to_string(),
        };

        let (pem, _) = crate::ssh_key::generate_ed25519_keypair().expect("keygen");
        let private_key = keys::decode_secret_key(&pem, None).expect("decode");
        let public_key = PublicKeyOrCertificate::from(private_key.public_key().clone());

        let result = handler.check_server_key(&public_key).await.expect("check");
        assert!(result, "TOFU handler should accept any key");

        let fp = observed.lock().await;
        assert!(fp.is_some(), "fingerprint should be recorded");
        assert!(
            fp.as_ref().is_some_and(|f| f.starts_with("SHA256:")),
            "fingerprint should start with SHA256:"
        );
    }

    #[test]
    fn stored_fixture_key_parses_with_pinned_fingerprint() {
        use crate::ssh_key::{
            FIXTURE_ED25519_FINGERPRINT, FIXTURE_ED25519_PEM, FIXTURE_ED25519_PUBLIC,
        };
        let private_key =
            keys::decode_secret_key(FIXTURE_ED25519_PEM, None).expect("fixture should decode");
        assert_eq!(
            compute_fingerprint(private_key.public_key()),
            FIXTURE_ED25519_FINGERPRINT
        );
        assert_eq!(
            private_key
                .public_key()
                .to_openssh()
                .expect("encode public key"),
            FIXTURE_ED25519_PUBLIC
        );
    }

    #[test]
    fn is_password_prompt_accepts_canonical_forms() {
        assert!(is_password_prompt("Password:"));
        assert!(is_password_prompt("password:"));
        assert!(is_password_prompt("PASSWORD:"));
        assert!(is_password_prompt("Password: "));
        assert!(is_password_prompt(" Password "));
        assert!(is_password_prompt("password"));
    }

    #[test]
    fn is_password_prompt_rejects_unrelated_or_compound_prompts() {
        // Compound prompts that include "password" but mean something else.
        assert!(!is_password_prompt("New password:"));
        assert!(!is_password_prompt("Verify password:"));
        assert!(!is_password_prompt("Enter new password:"));
        assert!(!is_password_prompt("Re-enter new password:"));
        // OTP / security challenges.
        assert!(!is_password_prompt("OTP:"));
        assert!(!is_password_prompt("Verification code:"));
        assert!(!is_password_prompt("Answer:"));
        // Empty / pathological.
        assert!(!is_password_prompt(""));
        assert!(!is_password_prompt(":"));
    }

    #[tokio::test]
    async fn handler_pinned_rejects_mismatch() {
        let observed = Arc::new(Mutex::new(None));
        let mut handler = BootstrapHandler {
            expected_fingerprint: Some("SHA256:wrong_fingerprint".to_string()),
            observed_fingerprint: Arc::clone(&observed),
            hostname: "test-host".to_string(),
        };

        let (pem, _) = crate::ssh_key::generate_ed25519_keypair().expect("keygen");
        let private_key = keys::decode_secret_key(&pem, None).expect("decode");
        let public_key = PublicKeyOrCertificate::from(private_key.public_key().clone());

        let result = handler.check_server_key(&public_key).await.expect("check");
        assert!(!result, "pinned handler should reject mismatched key");

        let fp = observed.lock().await;
        assert!(
            fp.is_none(),
            "fingerprint should not be recorded on mismatch"
        );
    }

    #[tokio::test]
    async fn handler_pinned_accepts_match() {
        let observed = Arc::new(Mutex::new(None));

        let (pem, _) = crate::ssh_key::generate_ed25519_keypair().expect("keygen");
        let private_key = keys::decode_secret_key(&pem, None).expect("decode");
        let expected_fp = compute_fingerprint(private_key.public_key());
        let public_key = PublicKeyOrCertificate::from(private_key.public_key().clone());

        let mut handler = BootstrapHandler {
            expected_fingerprint: Some(expected_fp.clone()),
            observed_fingerprint: Arc::clone(&observed),
            hostname: "test-host".to_string(),
        };

        let result = handler.check_server_key(&public_key).await.expect("check");
        assert!(result, "pinned handler should accept matching key");

        let fp = observed.lock().await;
        assert_eq!(fp.as_deref(), Some(expected_fp.as_str()));
    }

    /// russh 0.63 and later distinguishes a server-presented certificate from a raw
    /// public key. `BootstrapHandler` implements fingerprint-only trust (TOFU
    /// or a pinned expected fingerprint) with no certificate-authority
    /// semantics, so a certificate must be rejected outright — even under
    /// TOFU, which otherwise accepts any raw key unconditionally.
    #[tokio::test]
    async fn handler_rejects_certificate_even_under_tofu() {
        // Fixture from the upstream `ssh-key` crate's own test corpus
        // (`tests/examples/id_ed25519-cert.pub`): a syntactically valid,
        // signed ed25519 host certificate. Its CA is not trusted by anything
        // in this codebase — the point of the test is that certificates are
        // rejected structurally, before any signature or CA check would run.
        const CERT_PUB: &str = "ssh-ed25519-cert-v01@openssh.com AAAAIHNzaC1lZDI1NTE5LWNlcnQtdjAxQG9wZW5zc2guY29tAAAAIAYkJPGaYen7NK8MwZwWmNAyRaFNsc86AU9NObU2cM2uAAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqtiAAAAAAAAAAAAAAACAAAAB2VkMjU1MTkAAAAUAAAAEGhvc3QuZXhhbXBsZS5jb20AAAAAYkx3NwAAAAB8DuY3AAAAAAAAAAAAAAAAAAAAMwAAAAtzc2gtZWQyNTUxOQAAACCzPq7zfqLffKoBDe/eo04kH2XxtSmk9D7RQyf1xUqrYgAAAFMAAAALc3NoLWVkMjU1MTkAAABApVXBNiYPlPoa1BYH5G4NP9XtjTMZlm7HO5GdbLSvvAw5Vdob7Ka+23hB7isJKHYtzFGGSKXAqxp/Zi8REbCaAw== user@example.com";
        let cert = russh::keys::ssh_key::Certificate::from_openssh(CERT_PUB).expect("parse cert");

        let observed = Arc::new(Mutex::new(None));
        let mut handler = BootstrapHandler {
            expected_fingerprint: None,
            observed_fingerprint: Arc::clone(&observed),
            hostname: "test-host".to_string(),
        };

        let server_key = PublicKeyOrCertificate::Certificate(cert);
        let result = handler.check_server_key(&server_key).await.expect("check");
        assert!(!result, "certificates must be rejected, even under TOFU");

        let fp = observed.lock().await;
        assert!(
            fp.is_none(),
            "no fingerprint should be recorded for a rejected certificate"
        );
    }

    // ── LineBuffer tests ─────────────────────────────────────────────

    #[tokio::test]
    async fn line_buffer_emits_complete_lines() {
        let (tx, mut rx) = mpsc::channel(100);
        let mut buf = LineBuffer::new(OutputStreamType::Stdout, Some(tx));

        buf.push(b"hello\nworld\n");

        let line1 = rx.recv().await.expect("should receive first line");
        assert_eq!(line1.text, "hello");
        assert_eq!(line1.stream, OutputStreamType::Stdout);

        let line2 = rx.recv().await.expect("should receive second line");
        assert_eq!(line2.text, "world");
    }

    #[tokio::test]
    async fn line_buffer_holds_partial_lines() {
        let (tx, mut rx) = mpsc::channel(100);
        let mut buf = LineBuffer::new(OutputStreamType::Stdout, Some(tx));

        buf.push(b"partial");

        // No complete line yet — channel should be empty.
        assert!(
            rx.try_recv().is_err(),
            "partial line should not be sent yet"
        );

        // Now complete the line.
        buf.push(b" end\n");
        let line = rx.recv().await.expect("should receive completed line");
        assert_eq!(line.text, "partial end");
    }

    #[tokio::test]
    async fn line_buffer_flush_emits_remaining() {
        let (tx, mut rx) = mpsc::channel(100);
        let mut buf = LineBuffer::new(OutputStreamType::Stderr, Some(tx));

        buf.push(b"trailing");
        buf.flush();

        let line = rx.recv().await.expect("flush should emit partial");
        assert_eq!(line.text, "trailing");
        assert_eq!(line.stream, OutputStreamType::Stderr);

        let output = buf.into_output();
        assert_eq!(output, "trailing\n");
    }

    #[tokio::test]
    async fn line_buffer_respects_output_limit() {
        let mut buf = LineBuffer::new(OutputStreamType::Stdout, None);

        // Push data exceeding MAX_OUTPUT_BYTES (10 MB).
        let big_line = "x".repeat(1_000_000);
        for _ in 0..12 {
            let mut data = big_line.clone();
            data.push('\n');
            buf.push(data.as_bytes());
        }

        assert!(buf.truncated, "buffer should be marked as truncated");
        let output = buf.into_output();
        assert!(
            output.contains("[output truncated at 10 MB]"),
            "output should contain truncation marker"
        );
    }

    #[tokio::test]
    async fn line_buffer_streams_all_lines_even_after_truncation() {
        let (tx, mut rx) = mpsc::channel(100);
        let mut buf = LineBuffer::new(OutputStreamType::Stdout, Some(tx));

        // Push data exceeding MAX_OUTPUT_BYTES (10 MB).
        let big_line = "x".repeat(1_000_000);
        for _ in 0..12 {
            let mut data = big_line.clone();
            data.push('\n');
            buf.push(data.as_bytes());
        }

        // All 12 lines should be streamed even though accumulation is truncated.
        let mut streamed_count = 0;
        while rx.try_recv().is_ok() {
            streamed_count += 1;
        }
        assert_eq!(
            streamed_count, 12,
            "all lines should be streamed regardless of truncation"
        );
    }

    #[tokio::test]
    async fn line_buffer_works_without_sender() {
        let mut buf = LineBuffer::new(OutputStreamType::Stdout, None);

        buf.push(b"line1\nline2\n");
        buf.flush();

        let output = buf.into_output();
        assert_eq!(output, "line1\nline2\n");
    }

    #[tokio::test]
    async fn line_buffer_flush_noop_when_empty() {
        let mut buf = LineBuffer::new(OutputStreamType::Stdout, None);
        buf.flush();
        let output = buf.into_output();
        assert!(output.is_empty());
    }

    #[test]
    fn timeout_probe_passes_only_for_gnu_semantics() {
        assert!(timeout_probe_passes(0, 124));
        assert!(!timeout_probe_passes(0, 143));
        assert!(!timeout_probe_passes(127, 127));
        assert!(!timeout_probe_passes(1, 124));
    }

    #[test]
    fn parse_probed_timeout_path_accepts_only_one_absolute_clean_path() {
        assert_eq!(
            parse_probed_timeout_path("/usr/bin/timeout\n").as_deref(),
            Some("/usr/bin/timeout")
        );
        assert_eq!(parse_probed_timeout_path("timeout\n"), None);
        assert_eq!(
            parse_probed_timeout_path("alias timeout='busybox timeout'"),
            None
        );
        assert_eq!(
            parse_probed_timeout_path("/usr/bin/timeout\n/bin/timeout"),
            None
        );
        assert_eq!(parse_probed_timeout_path("/usr/bin/time\tout"), None);
        assert_eq!(parse_probed_timeout_path(""), None);
    }

    /// Scripted runner: pops one scripted reply per call and records every
    /// `(command, budget)` pair.
    struct ProbeScript {
        replies: parking_lot::Mutex<std::collections::VecDeque<Result<RemoteCommandResult>>>,
        calls: parking_lot::Mutex<Vec<(String, Duration)>>,
    }

    impl ProbeScript {
        fn new(replies: Vec<Result<RemoteCommandResult>>) -> Self {
            Self {
                replies: parking_lot::Mutex::new(replies.into()),
                calls: parking_lot::Mutex::new(Vec::new()),
            }
        }

        async fn run(&self) -> Option<String> {
            probe_timeout_path(|command, budget| {
                self.calls.lock().push((command, budget));
                let reply = self
                    .replies
                    .lock()
                    .pop_front()
                    .unwrap_or_else(|| Err(report!(Error::SshCommandTimedOut(budget))));
                async move { reply }
            })
            .await
        }

        fn commands(&self) -> Vec<String> {
            self.calls.lock().iter().map(|(c, _)| c.clone()).collect()
        }
    }

    fn reply(stdout: &str, exit_code: u32) -> Result<RemoteCommandResult> {
        Ok(RemoteCommandResult {
            stdout: stdout.to_string(),
            stderr: String::new(),
            exit_code,
        })
    }

    fn exec_error() -> Result<RemoteCommandResult> {
        Err(report!(Error::SshCommandTimedOut(Duration::from_secs(10))))
    }

    #[tokio::test]
    async fn probe_full_success_returns_unescaped_path_and_runs_literal_commands() {
        let script = ProbeScript::new(vec![
            reply("/usr/bin/timeout\n", 0),
            reply("", 0),
            reply("", 124),
        ]);
        assert_eq!(script.run().await.as_deref(), Some("/usr/bin/timeout"));
        assert_eq!(
            script.commands(),
            vec![
                "command -v timeout",
                "'/usr/bin/timeout' -k 1 1 true",
                "'/usr/bin/timeout' -k 1 0.2 sleep 5",
            ]
        );
        for (command, budget) in script.calls.lock().iter() {
            assert_eq!(*budget, Duration::from_secs(10), "{command}");
        }
    }

    #[tokio::test]
    async fn probe_rejects_failed_lookup_without_further_calls() {
        let script = ProbeScript::new(vec![reply("/usr/bin/timeout\n", 1)]);
        assert_eq!(script.run().await, None);
        assert_eq!(script.commands(), vec!["command -v timeout"]);
    }

    #[tokio::test]
    async fn probe_rejects_relative_path_without_further_calls() {
        let script = ProbeScript::new(vec![reply("timeout\n", 0)]);
        assert_eq!(script.run().await, None);
        assert_eq!(script.commands().len(), 1);
    }

    #[tokio::test]
    async fn probe_rejects_noop_failure_and_non_gnu_expiry_code() {
        let script = ProbeScript::new(vec![
            reply("/usr/bin/timeout\n", 0),
            reply("", 1),
            reply("", 124),
        ]);
        assert_eq!(script.run().await, None);
        let script = ProbeScript::new(vec![
            reply("/usr/bin/timeout\n", 0),
            reply("", 0),
            reply("", 143),
        ]);
        assert_eq!(script.run().await, None);
        // Swapped arguments would read (noop=124, expiry=0) as a pass.
        let script = ProbeScript::new(vec![
            reply("/usr/bin/timeout\n", 0),
            reply("", 124),
            reply("", 0),
        ]);
        assert_eq!(script.run().await, None);
    }

    #[tokio::test]
    async fn probe_exec_error_at_any_step_disables_wrapper() {
        for failing_step in 0..3 {
            let mut replies = vec![reply("/usr/bin/timeout\n", 0), reply("", 0), reply("", 124)];
            replies[failing_step] = exec_error();
            let script = ProbeScript::new(replies);
            assert_eq!(script.run().await, None, "step {failing_step}");
            assert_eq!(script.commands().len(), failing_step + 1);
        }
    }

    #[tokio::test]
    async fn probe_cache_probes_once_and_caches_both_verdicts() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let count = AtomicUsize::new(0);
        let cache = TimeoutProbeCache::default();
        let probe = || async {
            count.fetch_add(1, Ordering::SeqCst);
            Some("/usr/bin/timeout".to_string())
        };
        assert_eq!(
            cache.get_or_probe(probe()).await.as_deref(),
            Some("/usr/bin/timeout")
        );
        assert_eq!(
            cache.get_or_probe(probe()).await.as_deref(),
            Some("/usr/bin/timeout")
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);

        let none_count = AtomicUsize::new(0);
        let none_cache = TimeoutProbeCache::default();
        let none_probe = || async {
            none_count.fetch_add(1, Ordering::SeqCst);
            None
        };
        assert_eq!(none_cache.get_or_probe(none_probe()).await, None);
        assert_eq!(none_cache.get_or_probe(none_probe()).await, None);
        assert_eq!(none_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn remote_command_finished_requires_both_eof_and_exit_status() {
        assert!(!remote_command_finished(false, None));
        assert!(!remote_command_finished(true, None));
        assert!(!remote_command_finished(false, Some(0)));
        assert!(remote_command_finished(true, Some(1)));
    }

    #[cfg(feature = "interactive")]
    #[test]
    fn sigint_drain_finished_stops_on_exit_or_close_only() {
        assert!(sigint_drain_finished(None));
        assert!(sigint_drain_finished(Some(&ChannelMsg::ExitStatus {
            exit_status: 130
        })));
        assert!(sigint_drain_finished(Some(&ChannelMsg::Eof)));
        assert!(sigint_drain_finished(Some(&ChannelMsg::Close)));
        assert!(!sigint_drain_finished(Some(&ChannelMsg::Success)));
        assert!(!sigint_drain_finished(Some(&ChannelMsg::WindowAdjusted {
            new_size: 1
        })));
    }

    #[test]
    fn client_config_enables_keepalive() {
        let config = build_ssh_client_config();

        // Verify keepalive_interval is set to SSH_KEEPALIVE_INTERVAL.
        assert_eq!(
            config.keepalive_interval,
            Some(SSH_KEEPALIVE_INTERVAL),
            "keepalive_interval should be set to SSH_KEEPALIVE_INTERVAL (15s)"
        );

        // Verify keepalive_max is set to SSH_KEEPALIVE_MAX.
        assert_eq!(
            config.keepalive_max, SSH_KEEPALIVE_MAX,
            "keepalive_max should be set to SSH_KEEPALIVE_MAX (4)"
        );

        // Verify inactivity_timeout is None (not a hard timeout).
        assert_eq!(
            config.inactivity_timeout, None,
            "inactivity_timeout should be None to allow graceful keepalive detection"
        );
    }
}

#[cfg(all(test, feature = "interactive"))]
mod interactive_timeout_tests {
    use super::*;
    use std::time::Duration;

    // The deadline policy: `Some(budget)` resolves after the budget elapses;
    // `None` never resolves. Tested via `tokio::time::timeout` under
    // `start_paused` — the paused runtime auto-advances to the nearest timer
    // when all tasks are parked, so racing two timers resolves deterministically
    // by earliest deadline, with NO new dependency and NO manual `advance`.
    #[tokio::test(start_paused = true)]
    async fn some_budget_resolves_after_it_elapses() {
        let mut fut = Box::pin(interactive_deadline(Some(Duration::from_secs(7200))));
        // A 7199s timeout fires before the 7200s budget → still pending.
        assert!(
            tokio::time::timeout(Duration::from_secs(7199), &mut fut)
                .await
                .is_err(),
            "deadline must not resolve before the budget elapses"
        );
        // 2 more seconds crosses 7200s → the budget future now resolves first.
        assert!(
            tokio::time::timeout(Duration::from_secs(2), &mut fut)
                .await
                .is_ok(),
            "deadline must resolve once the budget elapses"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn none_budget_never_resolves() {
        let fut = interactive_deadline(None);
        assert!(
            tokio::time::timeout(Duration::from_secs(100_000), fut)
                .await
                .is_err(),
            "a None budget must never resolve"
        );
    }

    /// Scripted channel: each step waits `delay` then yields its message;
    /// once the script is exhausted `next_msg` pends forever.
    struct FakeChannel {
        script: std::collections::VecDeque<(Duration, Option<ChannelMsg>)>,
        writes: Vec<Vec<u8>>,
        signals: Vec<russh::Sig>,
        fail_write: bool,
        fail_signal: bool,
        block_write: bool,
        block_signal: bool,
        block_close: bool,
        closes: usize,
    }

    impl FakeChannel {
        fn new(script: Vec<(Duration, Option<ChannelMsg>)>) -> Self {
            Self {
                script: script.into(),
                writes: Vec::new(),
                signals: Vec::new(),
                fail_write: false,
                fail_signal: false,
                block_write: false,
                block_signal: false,
                block_close: false,
                closes: 0,
            }
        }
    }

    #[async_trait::async_trait]
    impl DeadlineChannel for FakeChannel {
        async fn send_bytes(&mut self, bytes: &[u8]) -> std::result::Result<(), russh::Error> {
            self.writes.push(bytes.to_vec());
            if self.block_write {
                // Models a write stalled on remote window space.
                return std::future::pending().await;
            }
            if self.fail_write {
                Err(russh::Error::Inconsistent)
            } else {
                Ok(())
            }
        }

        async fn next_msg(&mut self) -> Option<ChannelMsg> {
            let Some((delay, msg)) = self.script.pop_front() else {
                return std::future::pending().await;
            };
            tokio::time::sleep(delay).await;
            msg
        }

        async fn send_signal(&mut self, sig: russh::Sig) -> std::result::Result<(), russh::Error> {
            self.signals.push(sig);
            if self.block_signal {
                return std::future::pending().await;
            }
            if self.fail_signal {
                Err(russh::Error::Inconsistent)
            } else {
                Ok(())
            }
        }

        async fn close_channel(&mut self) -> std::result::Result<(), russh::Error> {
            self.closes += 1;
            if self.block_close {
                return std::future::pending().await;
            }
            Ok(())
        }
    }

    fn data(text: &str) -> ChannelMsg {
        ChannelMsg::Data {
            data: text.as_bytes().to_vec().into(),
        }
    }

    fn stderr(text: &str) -> ChannelMsg {
        ChannelMsg::ExtendedData {
            data: text.as_bytes().to_vec().into(),
            ext: 1,
        }
    }

    fn exit(code: u32) -> ChannelMsg {
        ChannelMsg::ExitStatus { exit_status: code }
    }

    fn now(msg: ChannelMsg) -> (Duration, Option<ChannelMsg>) {
        (Duration::ZERO, Some(msg))
    }

    /// russh can deliver a whole receive window (2 MiB) as one message. The
    /// controller drops a connection that sends more than 1 MiB at once, so
    /// the output must leave in small pieces, complete and in order.
    #[test]
    fn a_full_window_of_output_is_forwarded_in_small_pieces() {
        let (tx, mut rx) = mpsc::channel(100);
        let mut state = InteractiveSessionState::new();
        // Three-byte characters never line up with a power-of-two piece size.
        let output = "€".repeat(2 * 1024 * 1024 / 3);

        state.handle_channel_data(output.as_bytes(), OutputStreamType::Stdout, &tx);
        state.flush_pending_output(&tx, "final ");

        let mut forwarded = String::new();
        while let Ok(line) = rx.try_recv() {
            assert!(
                line.text.len()
                    < InteractiveSessionState::PTY_FLUSH_SIZE_THRESHOLD
                        + InteractiveSessionState::MAX_DATA_PIECE,
                "piece of {} bytes is too large",
                line.text.len()
            );
            forwarded.push_str(&line.text);
        }
        assert!(
            forwarded == output,
            "output must arrive complete and in order"
        );
        assert!(state.accumulated_output == output);
    }

    /// Crossing the output limit must drop only the piece that crosses it, not
    /// the whole message.
    #[test]
    fn output_is_cut_close_to_the_limit() {
        let (tx, _rx) = mpsc::channel(1);
        let mut state = InteractiveSessionState::new();
        state.accumulated_output = "a".repeat(InteractiveSessionState::MAX_OUTPUT - 1024 * 1024);

        state.handle_channel_data(&vec![b'b'; 2 * 1024 * 1024], OutputStreamType::Stdout, &tx);

        assert!(state.truncated);
        let kept = state
            .accumulated_output
            .strip_suffix(InteractiveSessionState::TRUNCATION_MARKER)
            .map(str::len);
        assert_eq!(kept, Some(InteractiveSessionState::MAX_OUTPUT));
    }

    /// Run the ladder with the production grace and assert it reports
    /// `TimedOut`.
    async fn run_ladder(
        channel: &mut FakeChannel,
    ) -> mpsc::Receiver<uptrakit_command::UpdateOutputLine> {
        let (tx, rx) = mpsc::channel(16);
        let mut state = InteractiveSessionState::new();
        let Err(err) =
            terminate_on_deadline(channel, &mut state, &tx, INTERACTIVE_SIGINT_GRACE).await;
        assert!(matches!(
            err.current_context(),
            uptrakit_command::CommandError::TimedOut
        ));
        assert_eq!(channel.closes, 1, "every ladder run closes the channel");
        rx
    }

    /// A stalled KILL request must not keep the ladder from closing the
    /// channel, the only step that reaches a privileged session.
    #[tokio::test(start_paused = true)]
    async fn ladder_closes_the_channel_when_the_kill_request_stalls() {
        let mut channel = FakeChannel::new(Vec::new());
        channel.block_signal = true;
        let started = tokio::time::Instant::now();
        run_ladder(&mut channel).await;

        assert_eq!(channel.signals.len(), 1);
        assert_eq!(
            started.elapsed(),
            INTERACTIVE_SIGINT_GRACE + INTERACTIVE_CLOSE_GRACE
        );
    }

    /// A server that never takes the close must not keep the deadline from
    /// reporting.
    #[tokio::test(start_paused = true)]
    async fn ladder_reports_timeout_when_the_channel_close_stalls() {
        let mut channel = FakeChannel::new(vec![now(exit(130))]);
        channel.block_close = true;
        let started = tokio::time::Instant::now();
        run_ladder(&mut channel).await;

        assert_eq!(started.elapsed(), INTERACTIVE_CLOSE_GRACE);
    }

    #[tokio::test(start_paused = true)]
    async fn ladder_forwards_output_and_reports_timeout_when_remote_exits() {
        let mut channel = FakeChannel::new(vec![
            now(data("out\n")),
            now(stderr("err\n")),
            now(exit(130)),
        ]);
        let mut rx = run_ladder(&mut channel).await;

        assert_eq!(channel.writes, vec![vec![0x03u8]]);
        assert!(channel.signals.is_empty(), "drain finished: no kill");
        let first = rx.try_recv().expect("stdout line");
        assert_eq!(first.text, "out\n");
        assert!(matches!(first.stream, OutputStreamType::Stdout));
        let second = rx.try_recv().expect("stderr line");
        assert_eq!(second.text, "err\n");
        assert!(matches!(second.stream, OutputStreamType::Stderr));
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn ladder_kills_once_when_drain_does_not_finish() {
        let mut channel = FakeChannel::new(vec![now(ChannelMsg::Success)]);
        let started = tokio::time::Instant::now();
        run_ladder(&mut channel).await;

        // Paused time jumps straight to the timer, so the drain bound is exact.
        assert_eq!(started.elapsed(), INTERACTIVE_SIGINT_GRACE);
        assert_eq!(channel.signals.len(), 1);
        assert!(matches!(channel.signals[0], russh::Sig::KILL));
    }

    #[tokio::test(start_paused = true)]
    async fn ladder_bounds_a_blocked_interrupt_write() {
        // The scripted exit would end the drain at once and prevent the KILL if
        // the write did not block, so the elapsed-equals-grace and one-KILL
        // assertions below prove the write blocked and the bound held.
        let mut channel = FakeChannel::new(vec![now(exit(0))]);
        channel.block_write = true;
        let started = tokio::time::Instant::now();
        // The outer limit turns a regression (unbounded write) into a failure
        // instead of a hang.
        tokio::time::timeout(Duration::from_secs(60), run_ladder(&mut channel))
            .await
            .expect("a blocked write must not keep the ladder from reporting");

        assert_eq!(started.elapsed(), INTERACTIVE_SIGINT_GRACE);
        assert_eq!(channel.writes, vec![vec![0x03u8]]);
        assert_eq!(channel.signals.len(), 1);
        assert!(matches!(channel.signals[0], russh::Sig::KILL));
    }

    #[tokio::test(start_paused = true)]
    async fn ladder_does_not_kill_when_exit_arrives_inside_grace() {
        let mut channel = FakeChannel::new(vec![(Duration::from_secs(4), Some(exit(130)))]);
        run_ladder(&mut channel).await;

        assert!(channel.signals.is_empty());
    }

    #[tracing_test::traced_test]
    #[tokio::test(start_paused = true)]
    async fn ladder_continues_after_failed_interrupt_write() {
        let mut channel = FakeChannel::new(vec![now(data("x"))]);
        channel.fail_write = true;
        run_ladder(&mut channel).await;

        assert!(logs_contain("failed to send interrupt to remote PTY"));
        assert_eq!(channel.writes.len(), 1);
        assert_eq!(channel.signals.len(), 1, "drain ran and timed out");
    }

    #[tracing_test::traced_test]
    #[tokio::test(start_paused = true)]
    async fn ladder_reports_timeout_when_kill_signal_fails() {
        let mut channel = FakeChannel::new(Vec::new());
        channel.fail_signal = true;
        run_ladder(&mut channel).await;

        assert!(logs_contain("SSH kill signal not delivered"));
        assert_eq!(channel.signals.len(), 1);
    }

    // ── Real russh channel against an in-process loopback server ──────
    //
    // The tests above drive the ladder through `FakeChannel`; these run it on
    // a real `russh::Channel<russh::client::Msg>`, so the production
    // `DeadlineChannel` adapter and the deadline arm of the interactive loop
    // are exercised end to end. The server is an in-process russh server on a
    // loopback socket that records what reaches it.

    /// What the in-process SSH server saw on its session channels.
    #[derive(Debug)]
    enum ServerEvent {
        /// Bytes written to the remote PTY.
        Data(Vec<u8>),
        /// An SSH "signal" channel request.
        Signal(russh::Sig),
        /// The client closed a session channel.
        Closed,
        /// A command run by the [`RemoteBehavior::GnuTimeout`] remote.
        Exec(String),
    }

    /// How the remote command behaves.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum RemoteBehavior {
        /// Runs forever and ignores the interrupt.
        Hang,
        /// Answers `\x03` the way a SIGINT-honouring remote does: one line of
        /// output, then exit status 130.
        ExitOnInterrupt,
        /// Ends by SIGKILL: `exit-signal`, EOF and close, no exit status.
        KilledBySignal,
        /// As `KilledBySignal`, with the EOF before the `exit-signal`.
        KilledBySignalAfterEof,
        /// Exits with status 0 and sends EOF, but never closes the channel.
        ExitWithoutClose,
        /// As `ExitWithoutClose`, with the EOF before the exit status.
        ExitAfterEofWithoutClose,
        /// Runs each command to completion on a host with GNU `timeout`.
        GnuTimeout,
    }

    /// Path the [`RemoteBehavior::GnuTimeout`] remote reports for `timeout`.
    const REMOTE_TIMEOUT_PATH: &str = "/opt/gnu/bin/timeout";

    /// Output and exit status of one command on the `GnuTimeout` remote.
    fn gnu_timeout_reply(command: &str) -> (String, u32) {
        if command == "command -v timeout" {
            (format!("{REMOTE_TIMEOUT_PATH}\n"), 0)
        } else if command.ends_with("sleep 5") {
            (String::new(), 124)
        } else if command.is_empty() {
            (String::new(), 127)
        } else {
            (String::new(), 0)
        }
    }

    /// Minimal russh server: accepts any password, session channel and exec
    /// request, and records PTY input, signal requests and channel closes. The
    /// remote command follows `behavior`.
    struct RecordingServer {
        events: mpsc::UnboundedSender<ServerEvent>,
        behavior: RemoteBehavior,
    }

    /// Output the remote writes after it receives the interrupt.
    const INTERRUPT_REPLY: &str = "interrupted\r\n";

    /// How long the remote takes to answer the interrupt. Far inside
    /// `INTERACTIVE_SIGINT_GRACE`, so a working drain always sees the reply,
    /// but far above the millisecond timer granularity, so a drain that does
    /// not wait (a zero grace) cannot catch the reply on a loopback round trip.
    const INTERRUPT_REPLY_DELAY: Duration = Duration::from_millis(250);

    impl russh::server::Handler for RecordingServer {
        type Error = russh::Error;

        async fn auth_password(
            &mut self,
            _user: &str,
            _password: &str,
        ) -> std::result::Result<russh::server::Auth, Self::Error> {
            Ok(russh::server::Auth::Accept)
        }

        async fn channel_open_session(
            &mut self,
            _channel: russh::Channel<russh::server::Msg>,
            reply: russh::server::ChannelOpenHandle,
            _session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            reply.accept().await;
            Ok(())
        }

        async fn exec_request(
            &mut self,
            channel: russh::ChannelId,
            data: &[u8],
            session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            session.channel_success(channel)?;
            let killed = |session: &mut russh::server::Session| {
                session.exit_signal_request(channel, russh::Sig::KILL, false, "", "")
            };
            match self.behavior {
                RemoteBehavior::Hang | RemoteBehavior::ExitOnInterrupt => Ok(()),
                RemoteBehavior::KilledBySignal => {
                    killed(session)?;
                    session.eof(channel)?;
                    session.close(channel)
                }
                RemoteBehavior::KilledBySignalAfterEof => {
                    session.eof(channel)?;
                    killed(session)?;
                    session.close(channel)
                }
                RemoteBehavior::ExitWithoutClose => {
                    session.exit_status_request(channel, 0)?;
                    session.eof(channel)
                }
                RemoteBehavior::ExitAfterEofWithoutClose => {
                    session.eof(channel)?;
                    session.exit_status_request(channel, 0)
                }
                RemoteBehavior::GnuTimeout => {
                    let command = String::from_utf8_lossy(data).into_owned();
                    let (output, status) = gnu_timeout_reply(&command);
                    record(&self.events, ServerEvent::Exec(command))?;
                    session.data(channel, output.into_bytes())?;
                    session.exit_status_request(channel, status)?;
                    session.eof(channel)?;
                    session.close(channel)
                }
            }
        }

        async fn data(
            &mut self,
            channel: russh::ChannelId,
            data: &[u8],
            session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            record(&self.events, ServerEvent::Data(data.to_vec()))?;
            if self.behavior == RemoteBehavior::ExitOnInterrupt && data == [0x03u8] {
                tokio::time::sleep(INTERRUPT_REPLY_DELAY).await;
                session.data(channel, INTERRUPT_REPLY.as_bytes().to_vec())?;
                session.exit_status_request(channel, 130)?;
            }
            Ok(())
        }

        async fn signal(
            &mut self,
            _channel: russh::ChannelId,
            signal: russh::Sig,
            _session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            record(&self.events, ServerEvent::Signal(signal))
        }

        async fn channel_close(
            &mut self,
            _channel: russh::ChannelId,
            _session: &mut russh::server::Session,
        ) -> std::result::Result<(), Self::Error> {
            record(&self.events, ServerEvent::Closed)
        }
    }

    /// Forward a server event to the test; a dropped receiver ends the
    /// server session.
    fn record(
        events: &mpsc::UnboundedSender<ServerEvent>,
        event: ServerEvent,
    ) -> std::result::Result<(), russh::Error> {
        if events.send(event).is_err() {
            return Err(russh::Error::Disconnect);
        }
        Ok(())
    }

    /// Helper result: the tests turn a setup failure into a panic.
    type SetupResult<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

    /// Start a one-connection russh server on loopback and connect an
    /// authenticated client to it.
    async fn connect_loopback(
        behavior: RemoteBehavior,
    ) -> SetupResult<(
        Handle<BootstrapHandler>,
        mpsc::UnboundedReceiver<ServerEvent>,
    )> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let host_key = keys::decode_secret_key(crate::ssh_key::FIXTURE_ED25519_PEM, None)?;
        let mut server_config = russh::server::Config::default();
        server_config.keys = vec![host_key];
        server_config.auth_rejection_time = Duration::ZERO;
        let server_config = Arc::new(server_config);
        tokio::spawn(async move {
            // A server-side failure surfaces as a failed client handshake or
            // missing events; the session otherwise ends when the client
            // disconnects at test end.
            let served = async {
                let (socket, _) = listener.accept().await?;
                let handler = RecordingServer {
                    events: events_tx,
                    behavior,
                };
                russh::server::run_stream(server_config, socket, handler)
                    .await?
                    .await
            };
            if let Err(err) = served.await {
                tracing::debug!(error = %err, "loopback SSH server session ended");
            }
        });

        let socket = tokio::net::TcpStream::connect(addr).await?;
        let handler = BootstrapHandler {
            expected_fingerprint: Some(crate::ssh_key::FIXTURE_ED25519_FINGERPRINT.to_string()),
            observed_fingerprint: Arc::new(Mutex::new(None)),
            hostname: "loopback".to_string(),
        };
        let mut handle =
            client::connect_stream(Arc::new(client::Config::default()), socket, handler).await?;
        let auth = handle.authenticate_password("tester", "secret").await?;
        if !auth.success() {
            return Err("loopback server rejected the password".into());
        }
        Ok((handle, events_rx))
    }

    /// Open a session channel with a PTY and a remote command, as
    /// `exec_command_interactive` does.
    async fn open_interactive_channel(
        handle: &Handle<BootstrapHandler>,
    ) -> SetupResult<russh::Channel<russh::client::Msg>> {
        let channel = handle.channel_open_session().await?;
        channel
            .request_pty(false, "xterm-256color", 80, 24, 0, 0, &[])
            .await?;
        channel.exec(true, "update-that-hangs").await?;
        Ok(channel)
    }

    /// Everything the server has recorded so far. Opening (and waiting for)
    /// one more channel is the barrier: the server handles a connection's
    /// messages in order, and channel writes share the session's send queue,
    /// so once that open is confirmed every earlier write and signal request
    /// has reached the handler.
    async fn server_events(
        handle: &Handle<BootstrapHandler>,
        events: &mut mpsc::UnboundedReceiver<ServerEvent>,
    ) -> SetupResult<Vec<ServerEvent>> {
        handle.channel_open_session().await?;
        let mut seen = Vec::new();
        while let Ok(event) = events.try_recv() {
            seen.push(event);
        }
        Ok(seen)
    }

    fn assert_timed_out(err: &rootcause::Report<uptrakit_command::CommandError>) {
        assert!(
            matches!(
                err.current_context(),
                uptrakit_command::CommandError::TimedOut
            ),
            "deadline must report TimedOut, got {err:?}"
        );
    }

    // Real socket I/O against a local in-process server: documented exception
    // in docs/development/testing.md — a paused clock auto-advances to the
    // drain timer while the runtime waits on the socket, so the bound could
    // fire before the server's reply. The remote here never exits, so the only
    // real wait is the short grace passed in.
    #[tokio::test]
    async fn real_channel_ladder_interrupts_then_kills_then_closes() {
        let (handle, mut events) = connect_loopback(RemoteBehavior::Hang)
            .await
            .expect("loopback SSH session");
        let mut channel = open_interactive_channel(&handle)
            .await
            .expect("interactive channel");
        let (tx, _rx) = mpsc::channel(16);
        let mut state = InteractiveSessionState::new();

        let Err(err) =
            terminate_on_deadline(&mut channel, &mut state, &tx, Duration::from_millis(100)).await;
        assert_timed_out(&err);

        let seen = server_events(&handle, &mut events)
            .await
            .expect("server event barrier");
        assert_eq!(seen.len(), 3, "interrupt, KILL request, close: {seen:?}");
        assert!(
            matches!(&seen[0], ServerEvent::Data(bytes) if bytes.as_slice() == [0x03u8]),
            "the PTY must receive the SIGINT control character first: {seen:?}"
        );
        assert!(
            matches!(&seen[1], ServerEvent::Signal(russh::Sig::KILL)),
            "an unfinished drain must send a KILL signal request: {seen:?}"
        );
        assert!(
            matches!(&seen[2], ServerEvent::Closed),
            "the ladder must close the channel, so sshd hangs up the PTY: {seen:?}"
        );
    }

    // Real socket I/O against a local in-process server: documented exception
    // in docs/development/testing.md — a paused clock would auto-advance to the
    // deadline and grace timers while the runtime waits on the socket. Real
    // waits: the 100 ms budget plus the remote's `INTERRUPT_REPLY_DELAY`.
    #[tokio::test]
    async fn real_channel_deadline_drains_interrupt_reply_without_kill() {
        let (handle, mut events) = connect_loopback(RemoteBehavior::ExitOnInterrupt)
            .await
            .expect("loopback SSH session");
        let mut channel = open_interactive_channel(&handle)
            .await
            .expect("interactive channel");
        let (_stdin_tx, mut stdin_rx) = mpsc::channel::<Vec<u8>>(1);
        let (_signal_tx, mut signal_rx) = mpsc::channel::<i32>(1);
        let (attention_tx, _attention_rx) = mpsc::channel::<()>(1);
        let (output_tx, mut output_rx) = mpsc::channel(16);

        let result = SshSession::drive_interactive_ssh_session(
            &mut channel,
            &mut stdin_rx,
            &mut signal_rx,
            &attention_tx,
            &output_tx,
            Some(Duration::from_millis(100)),
        )
        .await;
        let Err(err) = result else {
            panic!("a remote that outlives its budget must not report success");
        };
        assert_timed_out(&err);

        let mut forwarded = String::new();
        while let Ok(line) = output_rx.try_recv() {
            forwarded.push_str(&line.text);
        }
        assert_eq!(
            forwarded, INTERRUPT_REPLY,
            "output sent after the interrupt must be forwarded during the drain"
        );

        let seen = server_events(&handle, &mut events)
            .await
            .expect("server event barrier");
        assert_eq!(
            seen.len(),
            2,
            "interrupt byte then close, no KILL: {seen:?}"
        );
        assert!(
            matches!(&seen[0], ServerEvent::Data(bytes) if bytes.as_slice() == [0x03u8]),
            "the PTY must receive the SIGINT control character: {seen:?}"
        );
        assert!(
            matches!(&seen[1], ServerEvent::Closed),
            "the ladder must close the channel after a finished drain: {seen:?}"
        );
    }

    /// Run the interactive loop, without a deadline, against a remote with the
    /// given behavior and return what it reports.
    async fn interactive_loop_result(
        behavior: RemoteBehavior,
    ) -> SetupResult<uptrakit_command::Result<uptrakit_command::CommandOutput>> {
        let (handle, _events) = connect_loopback(behavior).await?;
        let mut channel = open_interactive_channel(&handle).await?;
        let (_stdin_tx, mut stdin_rx) = mpsc::channel::<Vec<u8>>(1);
        let (_signal_tx, mut signal_rx) = mpsc::channel::<i32>(1);
        let (attention_tx, _attention_rx) = mpsc::channel::<()>(1);
        let (output_tx, _output_rx) = mpsc::channel(16);
        Ok(SshSession::drive_interactive_ssh_session(
            &mut channel,
            &mut stdin_rx,
            &mut signal_rx,
            &attention_tx,
            &output_tx,
            None,
        )
        .await)
    }

    // Real socket I/O against a local in-process server: documented exception
    // in docs/development/testing.md. No real wait.
    #[tokio::test]
    async fn real_channel_signal_death_is_not_a_success() {
        for behavior in [
            RemoteBehavior::KilledBySignal,
            RemoteBehavior::KilledBySignalAfterEof,
        ] {
            let result = interactive_loop_result(behavior)
                .await
                .expect("loopback SSH session");
            let Err(err) = result else {
                panic!("a signal-killed remote must not report success");
            };
            assert!(
                matches!(
                    err.current_context(),
                    uptrakit_command::CommandError::KilledBySignal(9)
                ),
                "got {err:?}"
            );
        }
    }

    fn loopback_session(handle: Handle<BootstrapHandler>) -> SshSession {
        SshSession {
            handle,
            hostname: "loopback".to_string(),
            server_software: None,
            timeout_probe: TimeoutProbeCache::default(),
        }
    }

    // Real socket I/O against a local in-process server: documented exception
    // in docs/development/testing.md. No real wait.
    #[tokio::test]
    async fn real_session_signal_death_of_a_command_is_typed() {
        for behavior in [
            RemoteBehavior::KilledBySignal,
            RemoteBehavior::KilledBySignalAfterEof,
        ] {
            let (handle, _events) = connect_loopback(behavior)
                .await
                .expect("loopback SSH session");
            let session = loopback_session(handle);
            let spec = uptrakit_command::CommandSpec::exec("ls", Vec::<String>::new());
            let err = crate::ssh_executor::run_remote_on(&session, &spec, None, false)
                .await
                .expect_err("a signal-killed remote command must fail");
            assert!(
                matches!(
                    err.current_context(),
                    uptrakit_command::CommandError::KilledBySignal(9)
                ),
                "got {err:?}"
            );
        }
    }

    // Real socket I/O against a local in-process server: documented exception
    // in docs/development/testing.md. No real wait unless the test fails.
    #[tokio::test]
    async fn real_session_command_completes_without_a_channel_close() {
        for behavior in [
            RemoteBehavior::ExitWithoutClose,
            RemoteBehavior::ExitAfterEofWithoutClose,
        ] {
            let (handle, _events) = connect_loopback(behavior)
                .await
                .expect("loopback SSH session");
            let session = loopback_session(handle);
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                session.exec_command_with_timeout("ls", Some(Duration::from_secs(60))),
            )
            .await
            .expect("the command must end at the exit status and EOF")
            .expect("exit 0");
            assert_eq!(result.exit_code, 0);
        }
    }

    // Real socket I/O against a local in-process server: documented exception
    // in docs/development/testing.md. The remote never answers, so the only
    // real wait is the short budget.
    #[tokio::test]
    async fn real_session_deadline_ends_a_command_and_closes_its_channel() {
        for wrapper in [None, Some(REMOTE_TIMEOUT_PATH)] {
            let (handle, mut events) = connect_loopback(RemoteBehavior::Hang)
                .await
                .expect("loopback SSH session");
            let session = loopback_session(handle);
            let verdict = session
                .timeout_probe
                .get_or_probe(async { wrapper.map(str::to_string) })
                .await;
            assert_eq!(verdict.as_deref(), wrapper);
            let spec = uptrakit_command::CommandSpec::exec("ls", Vec::<String>::new())
                .with_timeout(Duration::from_millis(200));
            let err = tokio::time::timeout(
                Duration::from_secs(10),
                crate::ssh_executor::run_remote_on(&session, &spec, None, false),
            )
            .await
            .expect("the deadline must end the command")
            .expect_err("a command past its deadline must fail");
            assert_eq!(
                matches!(
                    err.current_context(),
                    uptrakit_command::CommandError::TimedOut
                ),
                wrapper.is_some(),
                "got {err:?}"
            );
            assert_eq!(
                matches!(
                    err.current_context(),
                    uptrakit_command::CommandError::TimedOutUnkillable
                ),
                wrapper.is_none(),
                "got {err:?}"
            );
            let seen = server_events(&session.handle, &mut events)
                .await
                .expect("server events");
            assert!(
                seen.iter()
                    .any(|event| matches!(event, ServerEvent::Closed)),
                "the client must close the channel: {seen:?}"
            );
        }
    }

    // Real socket I/O against a local in-process server: documented exception
    // in docs/development/testing.md. No real wait.
    #[tokio::test]
    async fn real_session_probes_timeout_once_and_wraps_every_command() {
        let (handle, mut events) = connect_loopback(RemoteBehavior::GnuTimeout)
            .await
            .expect("loopback SSH session");
        let session = loopback_session(handle);
        let spec = uptrakit_command::CommandSpec::exec("ls", Vec::<String>::new());
        for _ in 0..2 {
            crate::ssh_executor::run_remote_on(&session, &spec, None, false)
                .await
                .expect("remote command");
        }

        let mut commands = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let ServerEvent::Exec(command) = event {
                commands.push(command);
            }
        }
        let probes = commands
            .iter()
            .filter(|command| *command == "command -v timeout")
            .count();
        assert_eq!(probes, 1, "one probe per session: {commands:?}");
        assert_eq!(
            commands.len(),
            5,
            "three probe steps, two runs: {commands:?}"
        );
        for command in &commands[3..] {
            assert!(
                command.contains(REMOTE_TIMEOUT_PATH) && command.contains("ls"),
                "each command must carry the wrapper: {command}"
            );
        }
    }
}
