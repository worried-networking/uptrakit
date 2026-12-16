//! Test doubles for [`RemoteExecutor`](crate::RemoteExecutor) and
//! [`CommandExecutor`](crate::CommandExecutor) consumers, plus the decorator
//! conformance check [`forwarding_gaps`].
//!
//! Compiled for this crate's own unit tests and behind the additive
//! `test-support` feature; downstream crates
//! enable it from `[dev-dependencies]` only
//! (`uptrakit-command = { workspace = true, features = ["test-support"] }`).

use std::collections::VecDeque;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::{
    CommandExecutor, CommandOutput, CommandSpec, NoopCommandExecutor, RemoteCommandResult,
    RemoteExecutor, StdioTunnel, UpdateOutputLine,
};

/// Scripted [`RemoteExecutor`] test double: answers first by command-substring
/// matcher rules, then by a FIFO queue, and records every command string it
/// was asked to execute.
///
/// Commands beyond the script succeed with empty output and exit code `0`.
/// Locks are `parking_lot` (this is library code — the workspace bans
/// `std::sync::Mutex` in async code) and guards are dropped before any
/// `.await`; the matcher is a plain field, set at construction, read-only
/// after.
pub struct ScriptedRemoteExecutor {
    matcher: Vec<(&'static str, RemoteCommandResult)>,
    results: parking_lot::Mutex<VecDeque<RemoteCommandResult>>,
    calls: parking_lot::Mutex<Vec<String>>,
}

impl ScriptedRemoteExecutor {
    /// Create a double that replays `results` in FIFO order.
    pub fn new(results: impl IntoIterator<Item = RemoteCommandResult>) -> Self {
        Self {
            matcher: Vec::new(),
            results: parking_lot::Mutex::new(results.into_iter().collect()),
            calls: parking_lot::Mutex::new(Vec::new()),
        }
    }

    /// Create a double that answers by first-matching command SUBSTRING
    /// (rule order matters); unmatched commands fall through to the FIFO
    /// queue, then to the empty-stdout exit-0 default. Use this whenever a
    /// test's assertions depend on WHICH command gets which answer rather
    /// than call order — FIFO scripts go silently green when the code under
    /// test reorders its commands.
    pub fn with_matcher(rules: Vec<(&'static str, RemoteCommandResult)>) -> Self {
        Self {
            matcher: rules,
            results: parking_lot::Mutex::new(VecDeque::new()),
            calls: parking_lot::Mutex::new(Vec::new()),
        }
    }

    /// Every command string passed to `exec_command`, in order.
    pub fn recorded_calls(&self) -> Vec<String> {
        self.calls.lock().clone()
    }
}

#[async_trait]
impl RemoteExecutor for ScriptedRemoteExecutor {
    async fn exec_command(&self, command: &str) -> crate::Result<RemoteCommandResult> {
        self.calls.lock().push(command.to_string());
        if let Some(result) = self
            .matcher
            .iter()
            .find(|(needle, _)| command.contains(needle))
            .map(|(_, r)| r.clone())
        {
            return Ok(result);
        }
        let result = self
            .results
            .lock()
            .pop_front()
            .unwrap_or_else(|| RemoteCommandResult {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: 0,
            });
        Ok(result)
    }
}

/// Command string that [`forwarding_gaps`] passes to `open_stdio_tunnel`.
///
/// Harmless if a misused `wrap` ever runs it on a real host: it only discards
/// its input.
pub const PROBE_TUNNEL_COMMAND: &str = "cat > /dev/null";

/// Bytes that [`forwarding_gaps`] writes through the decorated tunnel.
const PROBE_TUNNEL_BYTES: &[u8] = b"uptrakit-capability-probe-payload";

/// In-memory buffer size of each [`CapabilityProbeExecutor`] tunnel. A writer
/// that sends more bytes than this before the peer half is read blocks, so
/// tests keep payloads below this size.
pub const PROBE_TUNNEL_BUFFER_BYTES: usize = 64 * 1024;

impl StdioTunnel for tokio::io::DuplexStream {}

/// [`CommandExecutor`] test double that supports every optional capability
/// and records each call.
///
/// `execute` and `execute_quiet` record the spec and succeed with empty
/// output and exit code `0`. `open_stdio_tunnel` records the command and
/// returns one half of an in-memory [`tokio::io::duplex`] pair;
/// [`Self::take_tunnel_peer`] returns the other half, so a test can read the
/// bytes sent through the tunnel. Under the `interactive` feature,
/// `execute_interactive` records the spec and returns `UnsupportedOperation`,
/// because a test cannot build a real PTY handle.
#[derive(Default)]
pub struct CapabilityProbeExecutor {
    executed: parking_lot::Mutex<Vec<CommandSpec>>,
    tunnel_commands: parking_lot::Mutex<Vec<String>>,
    tunnel_peers: parking_lot::Mutex<VecDeque<tokio::io::DuplexStream>>,
    #[cfg(feature = "interactive")]
    interactive_specs: parking_lot::Mutex<Vec<CommandSpec>>,
}

impl CapabilityProbeExecutor {
    /// Create a probe with no recorded calls.
    pub fn new() -> Self {
        Self::default()
    }

    /// Every spec passed to `execute` or `execute_quiet`, in call order.
    pub fn executed_specs(&self) -> Vec<CommandSpec> {
        self.executed.lock().clone()
    }

    /// Every command passed to `open_stdio_tunnel`, in call order.
    pub fn tunnel_commands(&self) -> Vec<String> {
        self.tunnel_commands.lock().clone()
    }

    /// Remove and return the peer half of the oldest tunnel not yet taken.
    pub fn take_tunnel_peer(&self) -> Option<tokio::io::DuplexStream> {
        self.tunnel_peers.lock().pop_front()
    }

    /// Every spec passed to `execute_interactive`, in call order.
    #[cfg(feature = "interactive")]
    pub fn interactive_specs(&self) -> Vec<CommandSpec> {
        self.interactive_specs.lock().clone()
    }

    fn record_execution(&self, spec: &CommandSpec) -> CommandOutput {
        self.executed.lock().push(spec.clone());
        CommandOutput {
            output: String::new(),
            exit_code: 0,
        }
    }
}

#[async_trait]
impl CommandExecutor for CapabilityProbeExecutor {
    async fn execute(
        &self,
        spec: &CommandSpec,
        _output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> crate::Result<CommandOutput> {
        Ok(self.record_execution(spec))
    }

    async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput> {
        Ok(self.record_execution(spec))
    }

    fn supports_stdio_tunnel(&self) -> bool {
        true
    }

    async fn open_stdio_tunnel(&self, command: &str) -> crate::Result<Box<dyn StdioTunnel>> {
        let (ours, peer) = tokio::io::duplex(PROBE_TUNNEL_BUFFER_BYTES);
        self.tunnel_commands.lock().push(command.to_string());
        self.tunnel_peers.lock().push_back(peer);
        Ok(Box::new(ours))
    }

    #[cfg(feature = "interactive")]
    fn supports_interactive(&self) -> bool {
        true
    }

    #[cfg(feature = "interactive")]
    async fn execute_interactive(
        &self,
        spec: &CommandSpec,
        _output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> crate::Result<crate::executor::InteractiveHandle> {
        self.interactive_specs.lock().push(spec.clone());
        rootcause::bail!(crate::CommandError::UnsupportedOperation(
            "capability probe records interactive calls only".to_string()
        ))
    }
}

/// One defaulted [`CommandExecutor`] method that a decorator did not forward
/// to its inner executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ForwardingGap {
    /// `supports_stdio_tunnel()` returned `false` over a tunnel-capable inner executor.
    SupportsStdioTunnel,
    /// `open_stdio_tunnel()` failed, or did not reach the inner executor with the same command.
    OpenStdioTunnel,
    /// Bytes written to the returned tunnel did not arrive at the inner executor's tunnel.
    StdioTunnelBytes,
    /// `supports_stdio_tunnel()` returned `true` over an inner executor without tunnels.
    PhantomStdioTunnel,
    /// `supports_interactive()` returned `false` over an interactive-capable inner executor.
    #[cfg(feature = "interactive")]
    SupportsInteractive,
    /// `execute_interactive()` did not reach the inner executor exactly once,
    /// or returned `Ok` although the inner executor failed.
    #[cfg(feature = "interactive")]
    ExecuteInteractive,
    /// `supports_interactive()` returned `true` over an inner executor without PTY support.
    #[cfg(feature = "interactive")]
    PhantomInteractive,
}

/// Check that a decorator forwards every defaulted [`CommandExecutor`] method.
///
/// `wrap` builds the decorator under test around the inner executor it gets.
/// The check wraps a [`CapabilityProbeExecutor`] (every capability on) and a
/// [`NoopCommandExecutor`] (every capability off), calls each defaulted
/// method through the decorator, and returns one [`ForwardingGap`] per broken
/// forwarding contract: a capability reported differently from the inner
/// executor, a call that did not reach the inner executor or whose result was
/// replaced, or tunnel bytes that did not arrive. An empty list means the
/// decorator forwards everything. Call it from the tests of every decorator:
///
/// ```ignore
/// let gaps = forwarding_gaps(|inner| Arc::new(MyDecorator { inner }) as Arc<dyn CommandExecutor>).await;
/// assert!(gaps.is_empty(), "MyDecorator drops capabilities: {gaps:?}");
/// ```
///
/// When you add a defaulted method to [`CommandExecutor`], add a
/// [`ForwardingGap`] variant and a check for it here.
pub async fn forwarding_gaps<F>(wrap: F) -> Vec<ForwardingGap>
where
    F: Fn(Arc<dyn CommandExecutor>) -> Arc<dyn CommandExecutor>,
{
    let mut gaps = Vec::new();
    let probe = Arc::new(CapabilityProbeExecutor::new());
    let decorated = wrap(Arc::clone(&probe) as Arc<dyn CommandExecutor>);
    let plain = wrap(Arc::new(NoopCommandExecutor));

    if !decorated.supports_stdio_tunnel() {
        gaps.push(ForwardingGap::SupportsStdioTunnel);
    }
    if plain.supports_stdio_tunnel() {
        gaps.push(ForwardingGap::PhantomStdioTunnel);
    }
    match decorated.open_stdio_tunnel(PROBE_TUNNEL_COMMAND).await {
        Ok(mut tunnel) => {
            if probe.tunnel_commands() != [PROBE_TUNNEL_COMMAND] {
                gaps.push(ForwardingGap::OpenStdioTunnel);
            }
            if !tunnel_delivers_probe_bytes(tunnel.as_mut(), &probe).await {
                gaps.push(ForwardingGap::StdioTunnelBytes);
            }
        }
        Err(_) => gaps.push(ForwardingGap::OpenStdioTunnel),
    }

    #[cfg(feature = "interactive")]
    {
        if !decorated.supports_interactive() {
            gaps.push(ForwardingGap::SupportsInteractive);
        }
        if plain.supports_interactive() {
            gaps.push(ForwardingGap::PhantomInteractive);
        }
        let (output_tx, _output_rx) = mpsc::channel(1);
        let outcome = decorated
            .execute_interactive(&CommandSpec::shell("true"), &output_tx)
            .await;
        // The probe always returns an error, so an `Ok` outcome means the
        // decorator replaced the inner result instead of returning it.
        if outcome.is_ok() || probe.interactive_specs().len() != 1 {
            gaps.push(ForwardingGap::ExecuteInteractive);
        }
    }

    gaps
}

/// Write the probe payload through `tunnel`, close it, and report whether
/// the probe's peer half received exactly that payload.
async fn tunnel_delivers_probe_bytes(
    tunnel: &mut dyn StdioTunnel,
    probe: &CapabilityProbeExecutor,
) -> bool {
    if tunnel.write_all(PROBE_TUNNEL_BYTES).await.is_err() || tunnel.shutdown().await.is_err() {
        return false;
    }
    let Some(mut peer) = probe.take_tunnel_peer() else {
        return false;
    };
    let mut received = Vec::new();
    peer.read_to_end(&mut received).await.is_ok() && received == PROBE_TUNNEL_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replays_fifo_and_records_calls() {
        let exec = ScriptedRemoteExecutor::new([RemoteCommandResult {
            stdout: "one".to_string(),
            stderr: String::new(),
            exit_code: 1,
        }]);
        let first = exec.exec_command("cmd-a").await.expect("scripted result");
        let second = exec.exec_command("cmd-b").await.expect("default result");
        assert_eq!(first.stdout, "one");
        assert_eq!(first.exit_code, 1);
        assert_eq!(second.exit_code, 0);
        assert_eq!(exec.recorded_calls(), vec!["cmd-a", "cmd-b"]);
    }

    /// Decorator that forwards only the two required methods and inherits
    /// every default: the shape of the bug this check exists to catch.
    struct RequiredOnly {
        inner: Arc<dyn CommandExecutor>,
    }

    #[async_trait]
    impl CommandExecutor for RequiredOnly {
        async fn execute(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<CommandOutput> {
            self.inner.execute(spec, output_tx).await
        }

        async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput> {
            self.inner.execute_quiet(spec).await
        }
    }

    /// Decorator that claims tunnel support for every inner executor and
    /// never opens a tunnel.
    struct ClaimsTunnel {
        inner: Arc<dyn CommandExecutor>,
    }

    #[async_trait]
    impl CommandExecutor for ClaimsTunnel {
        async fn execute(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<CommandOutput> {
            self.inner.execute(spec, output_tx).await
        }

        async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput> {
            self.inner.execute_quiet(spec).await
        }

        fn supports_stdio_tunnel(&self) -> bool {
            true
        }
    }

    fn required_only(inner: Arc<dyn CommandExecutor>) -> Arc<dyn CommandExecutor> {
        Arc::new(RequiredOnly { inner })
    }

    #[tokio::test]
    async fn identity_wrapper_has_no_gaps() {
        let gaps = forwarding_gaps(|inner| inner).await;
        assert!(gaps.is_empty(), "{gaps:?}");
    }

    #[tokio::test]
    async fn required_only_decorator_reports_dropped_tunnel_pair() {
        let gaps = forwarding_gaps(required_only).await;
        assert!(
            gaps.contains(&ForwardingGap::SupportsStdioTunnel),
            "{gaps:?}"
        );
        assert!(gaps.contains(&ForwardingGap::OpenStdioTunnel), "{gaps:?}");
        assert!(
            !gaps.contains(&ForwardingGap::PhantomStdioTunnel),
            "{gaps:?}"
        );
        assert!(!gaps.contains(&ForwardingGap::StdioTunnelBytes), "{gaps:?}");
    }

    #[cfg(feature = "interactive")]
    #[tokio::test]
    async fn required_only_decorator_reports_dropped_interactive_pair() {
        let gaps = forwarding_gaps(required_only).await;
        assert!(
            gaps.contains(&ForwardingGap::SupportsInteractive),
            "{gaps:?}"
        );
        assert!(
            gaps.contains(&ForwardingGap::ExecuteInteractive),
            "{gaps:?}"
        );
        assert!(
            !gaps.contains(&ForwardingGap::PhantomInteractive),
            "{gaps:?}"
        );
    }

    #[tokio::test]
    async fn hardcoded_tunnel_claim_is_flagged() {
        let gaps =
            forwarding_gaps(|inner| Arc::new(ClaimsTunnel { inner }) as Arc<dyn CommandExecutor>)
                .await;
        assert!(
            gaps.contains(&ForwardingGap::PhantomStdioTunnel),
            "{gaps:?}"
        );
        assert!(gaps.contains(&ForwardingGap::OpenStdioTunnel), "{gaps:?}");
        assert!(
            !gaps.contains(&ForwardingGap::SupportsStdioTunnel),
            "{gaps:?}"
        );
    }

    /// Decorator that forwards the tunnel capability and opens the inner
    /// tunnel, but returns a different stream that is not connected to it.
    struct DetachedTunnel {
        inner: Arc<dyn CommandExecutor>,
    }

    #[async_trait]
    impl CommandExecutor for DetachedTunnel {
        async fn execute(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<CommandOutput> {
            self.inner.execute(spec, output_tx).await
        }

        async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput> {
            self.inner.execute_quiet(spec).await
        }

        fn supports_stdio_tunnel(&self) -> bool {
            self.inner.supports_stdio_tunnel()
        }

        async fn open_stdio_tunnel(&self, command: &str) -> crate::Result<Box<dyn StdioTunnel>> {
            drop(self.inner.open_stdio_tunnel(command).await?);
            let (detached, peer) = tokio::io::duplex(PROBE_TUNNEL_BUFFER_BYTES);
            drop(peer);
            Ok(Box::new(detached))
        }
    }

    #[tokio::test]
    async fn detached_tunnel_is_flagged() {
        let gaps =
            forwarding_gaps(|inner| Arc::new(DetachedTunnel { inner }) as Arc<dyn CommandExecutor>)
                .await;
        assert!(gaps.contains(&ForwardingGap::StdioTunnelBytes), "{gaps:?}");
        assert!(!gaps.contains(&ForwardingGap::OpenStdioTunnel), "{gaps:?}");
        assert!(
            !gaps.contains(&ForwardingGap::SupportsStdioTunnel),
            "{gaps:?}"
        );
        assert!(
            !gaps.contains(&ForwardingGap::PhantomStdioTunnel),
            "{gaps:?}"
        );
    }

    fn shell_text(spec: &CommandSpec) -> String {
        match &spec.mode {
            crate::types::CommandMode::Shell { command, .. } => command.clone(),
            crate::types::CommandMode::Exec { .. } => String::new(),
        }
    }

    #[tokio::test]
    async fn probe_returns_empty_success_and_records_specs_in_order() {
        let probe = CapabilityProbeExecutor::new();
        let (output_tx, _output_rx) = mpsc::channel(1);
        let streamed = probe
            .execute(&CommandSpec::shell("first"), &output_tx)
            .await
            .expect("execute succeeds");
        let quiet = probe
            .execute_quiet(&CommandSpec::shell("second"))
            .await
            .expect("execute_quiet succeeds");
        assert!(streamed.output.is_empty());
        assert_eq!(streamed.exit_code, 0);
        assert!(quiet.output.is_empty());
        assert_eq!(quiet.exit_code, 0);
        let recorded: Vec<String> = probe.executed_specs().iter().map(shell_text).collect();
        assert_eq!(recorded, vec!["first", "second"]);
    }

    #[tokio::test]
    async fn tunnel_peers_are_taken_in_open_order() {
        let probe = CapabilityProbeExecutor::new();
        for (command, payload) in [("first", b"one"), ("second", b"two")] {
            let mut tunnel = probe
                .open_stdio_tunnel(command)
                .await
                .expect("tunnel opens");
            tunnel.write_all(payload).await.expect("write succeeds");
            tunnel.shutdown().await.expect("shutdown succeeds");
        }
        for expected in [b"one", b"two"] {
            let mut peer = probe.take_tunnel_peer().expect("peer available");
            let mut received = Vec::new();
            peer.read_to_end(&mut received).await.expect("peer reads");
            assert_eq!(received, expected);
        }
        assert!(probe.take_tunnel_peer().is_none());
        assert_eq!(probe.tunnel_commands(), vec!["first", "second"]);
    }

    #[cfg(feature = "interactive")]
    #[tokio::test]
    async fn interactive_specs_are_recorded_in_call_order() {
        let probe = CapabilityProbeExecutor::new();
        let (output_tx, _output_rx) = mpsc::channel(1);
        for command in ["first", "second"] {
            let outcome = probe
                .execute_interactive(&CommandSpec::shell(command), &output_tx)
                .await;
            assert!(outcome.is_err());
        }
        let recorded: Vec<String> = probe.interactive_specs().iter().map(shell_text).collect();
        assert_eq!(recorded, vec!["first", "second"]);
    }

    /// Decorator whose tunnel is live and accepts writes, but is not connected
    /// to the inner executor's tunnel: only the byte comparison can fail.
    struct UnconnectedLiveTunnel {
        inner: Arc<dyn CommandExecutor>,
        peers: parking_lot::Mutex<Vec<tokio::io::DuplexStream>>,
    }

    #[async_trait]
    impl CommandExecutor for UnconnectedLiveTunnel {
        async fn execute(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<CommandOutput> {
            self.inner.execute(spec, output_tx).await
        }

        async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput> {
            self.inner.execute_quiet(spec).await
        }

        fn supports_stdio_tunnel(&self) -> bool {
            self.inner.supports_stdio_tunnel()
        }

        async fn open_stdio_tunnel(&self, command: &str) -> crate::Result<Box<dyn StdioTunnel>> {
            drop(self.inner.open_stdio_tunnel(command).await?);
            let (ours, peer) = tokio::io::duplex(PROBE_TUNNEL_BUFFER_BYTES);
            self.peers.lock().push(peer);
            Ok(Box::new(ours))
        }
    }

    #[tokio::test]
    async fn unconnected_live_tunnel_fails_only_the_byte_comparison() {
        let gaps = forwarding_gaps(|inner| {
            Arc::new(UnconnectedLiveTunnel {
                inner,
                peers: parking_lot::Mutex::new(Vec::new()),
            }) as Arc<dyn CommandExecutor>
        })
        .await;
        assert!(gaps.contains(&ForwardingGap::StdioTunnelBytes), "{gaps:?}");
        assert!(!gaps.contains(&ForwardingGap::OpenStdioTunnel), "{gaps:?}");
        assert!(
            !gaps.contains(&ForwardingGap::SupportsStdioTunnel),
            "{gaps:?}"
        );
        assert!(
            !gaps.contains(&ForwardingGap::PhantomStdioTunnel),
            "{gaps:?}"
        );
    }

    /// Decorator that opens the inner tunnel with a rewritten command.
    struct RewritesTunnelCommand {
        inner: Arc<dyn CommandExecutor>,
    }

    #[async_trait]
    impl CommandExecutor for RewritesTunnelCommand {
        async fn execute(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<CommandOutput> {
            self.inner.execute(spec, output_tx).await
        }

        async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput> {
            self.inner.execute_quiet(spec).await
        }

        fn supports_stdio_tunnel(&self) -> bool {
            self.inner.supports_stdio_tunnel()
        }

        async fn open_stdio_tunnel(&self, command: &str) -> crate::Result<Box<dyn StdioTunnel>> {
            self.inner
                .open_stdio_tunnel(&format!("sudo {command}"))
                .await
        }
    }

    #[tokio::test]
    async fn rewritten_tunnel_command_is_flagged() {
        let gaps = forwarding_gaps(|inner| {
            Arc::new(RewritesTunnelCommand { inner }) as Arc<dyn CommandExecutor>
        })
        .await;
        assert!(gaps.contains(&ForwardingGap::OpenStdioTunnel), "{gaps:?}");
        assert!(!gaps.contains(&ForwardingGap::StdioTunnelBytes), "{gaps:?}");
        assert!(
            !gaps.contains(&ForwardingGap::SupportsStdioTunnel),
            "{gaps:?}"
        );
        assert!(
            !gaps.contains(&ForwardingGap::PhantomStdioTunnel),
            "{gaps:?}"
        );
    }

    /// Decorator that never calls the inner `open_stdio_tunnel` and serves its
    /// own tunnel instead.
    struct OwnTunnelOnly {
        inner: Arc<dyn CommandExecutor>,
        peers: parking_lot::Mutex<Vec<tokio::io::DuplexStream>>,
    }

    #[async_trait]
    impl CommandExecutor for OwnTunnelOnly {
        async fn execute(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<CommandOutput> {
            self.inner.execute(spec, output_tx).await
        }

        async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput> {
            self.inner.execute_quiet(spec).await
        }

        fn supports_stdio_tunnel(&self) -> bool {
            self.inner.supports_stdio_tunnel()
        }

        async fn open_stdio_tunnel(&self, _command: &str) -> crate::Result<Box<dyn StdioTunnel>> {
            let (ours, peer) = tokio::io::duplex(PROBE_TUNNEL_BUFFER_BYTES);
            self.peers.lock().push(peer);
            Ok(Box::new(ours))
        }
    }

    #[tokio::test]
    async fn own_tunnel_without_inner_peer_is_flagged() {
        let gaps = forwarding_gaps(|inner| {
            Arc::new(OwnTunnelOnly {
                inner,
                peers: parking_lot::Mutex::new(Vec::new()),
            }) as Arc<dyn CommandExecutor>
        })
        .await;
        assert!(gaps.contains(&ForwardingGap::OpenStdioTunnel), "{gaps:?}");
        assert!(gaps.contains(&ForwardingGap::StdioTunnelBytes), "{gaps:?}");
        assert!(
            !gaps.contains(&ForwardingGap::SupportsStdioTunnel),
            "{gaps:?}"
        );
        assert!(
            !gaps.contains(&ForwardingGap::PhantomStdioTunnel),
            "{gaps:?}"
        );
    }

    /// Decorator that claims PTY support for every inner executor while
    /// forwarding everything else.
    #[cfg(feature = "interactive")]
    struct ClaimsInteractive {
        inner: Arc<dyn CommandExecutor>,
    }

    #[cfg(feature = "interactive")]
    #[async_trait]
    impl CommandExecutor for ClaimsInteractive {
        async fn execute(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<CommandOutput> {
            self.inner.execute(spec, output_tx).await
        }

        async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput> {
            self.inner.execute_quiet(spec).await
        }

        fn supports_stdio_tunnel(&self) -> bool {
            self.inner.supports_stdio_tunnel()
        }

        async fn open_stdio_tunnel(&self, command: &str) -> crate::Result<Box<dyn StdioTunnel>> {
            self.inner.open_stdio_tunnel(command).await
        }

        fn supports_interactive(&self) -> bool {
            true
        }

        async fn execute_interactive(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<crate::executor::InteractiveHandle> {
            self.inner.execute_interactive(spec, output_tx).await
        }
    }

    /// Decorator that reaches the inner `execute_interactive` once, discards
    /// its result, and fabricates a successful handle.
    #[cfg(feature = "interactive")]
    struct FabricatesInteractiveSuccess {
        inner: Arc<dyn CommandExecutor>,
    }

    #[cfg(feature = "interactive")]
    #[async_trait]
    impl CommandExecutor for FabricatesInteractiveSuccess {
        async fn execute(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<CommandOutput> {
            self.inner.execute(spec, output_tx).await
        }

        async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput> {
            self.inner.execute_quiet(spec).await
        }

        fn supports_stdio_tunnel(&self) -> bool {
            self.inner.supports_stdio_tunnel()
        }

        async fn open_stdio_tunnel(&self, command: &str) -> crate::Result<Box<dyn StdioTunnel>> {
            self.inner.open_stdio_tunnel(command).await
        }

        fn supports_interactive(&self) -> bool {
            self.inner.supports_interactive()
        }

        async fn execute_interactive(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<crate::executor::InteractiveHandle> {
            drop(self.inner.execute_interactive(spec, output_tx).await);
            let (stdin_tx, _stdin_rx) = mpsc::channel(1);
            let (signal_tx, _signal_rx) = mpsc::channel(1);
            let (_attention_tx, attention_rx) = mpsc::channel(1);
            Ok(crate::executor::InteractiveHandle {
                child_pid: 0,
                stdin_tx,
                signal_tx,
                completion: tokio::spawn(async {
                    Ok(CommandOutput {
                        output: String::new(),
                        exit_code: 0,
                    })
                }),
                attention_rx,
            })
        }
    }

    #[cfg(feature = "interactive")]
    #[tokio::test]
    async fn fabricated_interactive_success_is_flagged() {
        let gaps = forwarding_gaps(|inner| {
            Arc::new(FabricatesInteractiveSuccess { inner }) as Arc<dyn CommandExecutor>
        })
        .await;
        assert!(
            gaps.contains(&ForwardingGap::ExecuteInteractive),
            "{gaps:?}"
        );
        assert!(
            !gaps.contains(&ForwardingGap::SupportsInteractive),
            "{gaps:?}"
        );
        assert!(
            !gaps.contains(&ForwardingGap::PhantomInteractive),
            "{gaps:?}"
        );
    }

    /// Decorator that calls the inner `execute_interactive` twice and returns
    /// the second result, the shape of a retry-on-error decorator.
    #[cfg(feature = "interactive")]
    struct CallsInnerInteractiveTwice {
        inner: Arc<dyn CommandExecutor>,
    }

    #[cfg(feature = "interactive")]
    #[async_trait]
    impl CommandExecutor for CallsInnerInteractiveTwice {
        async fn execute(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<CommandOutput> {
            self.inner.execute(spec, output_tx).await
        }

        async fn execute_quiet(&self, spec: &CommandSpec) -> crate::Result<CommandOutput> {
            self.inner.execute_quiet(spec).await
        }

        fn supports_stdio_tunnel(&self) -> bool {
            self.inner.supports_stdio_tunnel()
        }

        async fn open_stdio_tunnel(&self, command: &str) -> crate::Result<Box<dyn StdioTunnel>> {
            self.inner.open_stdio_tunnel(command).await
        }

        fn supports_interactive(&self) -> bool {
            self.inner.supports_interactive()
        }

        async fn execute_interactive(
            &self,
            spec: &CommandSpec,
            output_tx: &mpsc::Sender<UpdateOutputLine>,
        ) -> crate::Result<crate::executor::InteractiveHandle> {
            drop(self.inner.execute_interactive(spec, output_tx).await);
            self.inner.execute_interactive(spec, output_tx).await
        }
    }

    #[cfg(feature = "interactive")]
    #[tokio::test]
    async fn inner_interactive_called_twice_is_flagged() {
        let gaps = forwarding_gaps(|inner| {
            Arc::new(CallsInnerInteractiveTwice { inner }) as Arc<dyn CommandExecutor>
        })
        .await;
        assert!(
            gaps.contains(&ForwardingGap::ExecuteInteractive),
            "{gaps:?}"
        );
        assert!(
            !gaps.contains(&ForwardingGap::SupportsInteractive),
            "{gaps:?}"
        );
        assert!(
            !gaps.contains(&ForwardingGap::PhantomInteractive),
            "{gaps:?}"
        );
    }

    #[cfg(feature = "interactive")]
    #[tokio::test]
    async fn hardcoded_interactive_claim_is_flagged() {
        let gaps = forwarding_gaps(|inner| {
            Arc::new(ClaimsInteractive { inner }) as Arc<dyn CommandExecutor>
        })
        .await;
        assert!(
            gaps.contains(&ForwardingGap::PhantomInteractive),
            "{gaps:?}"
        );
        assert!(
            !gaps.contains(&ForwardingGap::SupportsInteractive),
            "{gaps:?}"
        );
        assert!(
            !gaps.contains(&ForwardingGap::ExecuteInteractive),
            "{gaps:?}"
        );
    }
}
