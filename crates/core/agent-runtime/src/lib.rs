use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub mod cli;
pub use cli::AgentRuntimeCommand;

use uptrakit_agent_core::{
    BackgroundOps, BgOpKind, ConnectionContext, InFlightUpdate, UpdateEvent,
    handle_graceful_shutdown, send_background_result, send_update_output, send_update_result,
    spawn_background, spawn_background_guarded,
};
use uptrakit_audit_log::{RuntimeAuditEmitter, RuntimeAuditEvent, RuntimeAuditForwarder};
use uptrakit_command::{
    CommandError, CommandExecutor, CommandSpec, LocalCommandExecutor, SudoAwareCommandExecutor,
    SudoContext,
};
use uptrakit_plugin_infrastructure_core::{HostCapabilities, HostRuntime, StandardHostRuntime};
use uptrakit_plugin_infrastructure_registry::{
    SudoCommandEntry, compatible_sudo_commands_for_host,
};
use uptrakit_shared_types::op_timeouts::{DISCOVERY_OP_TIMEOUT, VERSION_CHECK_OP_TIMEOUT};
use uptrakit_wire::{
    AuditEventPayload, Capability, ControllerMessage, DisconnectReason, HostInfo, RegisterPayload,
    ReportHostsPayload, ServiceMessage, ServiceTransport, SetUpdateFreezePayload, TransportError,
};

/// Bound on the connect-time sudoers self-verification. It sits on the
/// connect path before the initial host report, and its commands carry only
/// the 600 s default deadline each; past this bound the check is skipped for
/// this connection (warn-logged, no `sudoers_drift` recorded). Dropping the
/// check kills its running child (`kill_on_drop` in both executors).
const SUDOERS_DRIFT_CHECK_BUDGET: Duration = Duration::from_secs(30);

/// Connect-time sudoers self-verification.
/// Returns `true` when the live grants diverge from the declared entries.
/// Returns `false` (nothing to verify) when the agent runs as root, when
/// `sudo -n -l` fails (no passwordless sudo, so no managed drop-in), or when
/// the check itself fails (warn-logged). Reconnects happen after
/// bootstrap/sync and after agent restarts, so this one trigger covers both
/// "startup" and "sudoers-relevant config change".
async fn detect_sudoers_drift(
    executor: &dyn CommandExecutor,
    sources: &dyn SudoersDriftSources,
) -> bool {
    check_sudoers_drift(executor, sources.resolver(), async || {
        sources.declared_entries().await
    })
    .await
}

/// Where the connect-time drift check gets its two non-executor inputs: the
/// resolver that answers `id -u`, `sudo -V` and `command -v` exactly as
/// `bootstrap-host` resolves them, and the declared sudo entries. A trait so
/// tests can drive [`AgentRuntime::on_connected`] to a drift result.
#[async_trait::async_trait]
trait SudoersDriftSources: Send + Sync {
    fn resolver(&self) -> &dyn uptrakit_command::RemoteExecutor;
    async fn declared_entries(&self) -> Vec<SudoCommandEntry>;
}

/// Production sources: local resolution and the compiled-in plugin catalog.
struct LiveSudoersDriftSources {
    executor: Arc<dyn CommandExecutor>,
}

#[async_trait::async_trait]
impl SudoersDriftSources for LiveSudoersDriftSources {
    fn resolver(&self) -> &dyn uptrakit_command::RemoteExecutor {
        &uptrakit_command::LocalRemoteExecutor
    }

    async fn declared_entries(&self) -> Vec<SudoCommandEntry> {
        flatten_declared_entries(
            compatible_sudo_commands_for_host(Arc::clone(&self.executor)).await,
        )
    }
}

/// Drop the per-plugin grouping: drift compares against the union of entries.
fn flatten_declared_entries(
    per_plugin: Vec<(uptrakit_shared_types::PluginTypeId, Vec<SudoCommandEntry>)>,
) -> Vec<SudoCommandEntry> {
    per_plugin
        .into_iter()
        .flat_map(|(_plugin, entries)| entries)
        .collect()
}

/// Whether a failed `sudo -n -l` means only that this host grants the agent no
/// passwordless sudo. That is a normal state, not worth a warning: sudo exits
/// non-zero (the executor reports `CommandFailed`), or no sudo is installed.
fn has_no_passwordless_sudo(err: &CommandError) -> bool {
    match err {
        CommandError::CommandFailed(_) => true,
        CommandError::CommandSpawn(io) => io.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

/// [`detect_sudoers_drift`] with its collaborators injected: `executor` runs
/// `sudo -n -l`, `resolver` answers `id -u`, `sudo -V` and `command -v`, and
/// `entries` yields the declared sudo entries (called only once the live
/// grants are known).
async fn check_sudoers_drift(
    executor: &dyn CommandExecutor,
    resolver: &dyn uptrakit_command::RemoteExecutor,
    entries: impl AsyncFnOnce() -> Vec<SudoCommandEntry>,
) -> bool {
    let is_root = match uptrakit_agent_core::sudoers::detect_is_root(resolver).await {
        Ok(is_root) => is_root,
        Err(err) => {
            tracing::warn!(error = %err, "sudoers drift check skipped: root detection failed");
            true
        }
    };
    if is_root {
        return false;
    }
    let spec = CommandSpec::exec("sudo", ["-n".to_string(), "-l".to_string()]);
    let grants = match executor.execute_quiet(&spec).await {
        Ok(output) => output.output,
        Err(err) if has_no_passwordless_sudo(err.current_context()) => {
            tracing::debug!(error = %err, "sudoers drift check skipped: no passwordless sudo");
            return false;
        }
        Err(err) => {
            tracing::warn!(error = %err, "sudoers drift check skipped: `sudo -n -l` failed to run");
            return false;
        }
    };
    let entries = entries().await;
    match uptrakit_agent_core::sudoers::verify_sudoers(resolver, &grants, &entries).await {
        Ok(delta) if delta.is_empty() => false,
        Ok(delta) => {
            tracing::warn!(
                missing_commands = ?delta.missing_commands,
                missing_timeouts = ?delta.missing_timeouts,
                "sudoers drift: live grants diverge from declared plugin sudo entries"
            );
            true
        }
        Err(err) => {
            tracing::warn!(error = %err, "sudoers self-verification failed; drift not recorded");
            false
        }
    }
}

/// Run the drift `check` under [`SUDOERS_DRIFT_CHECK_BUDGET`] and, when it
/// reports drift, record the `sudoers_drift` feature on `host_info`. A check
/// that exceeds the budget records nothing.
async fn record_sudoers_drift(host_info: &mut HostInfo, check: impl Future<Output = bool>) {
    let drift = tokio::time::timeout(SUDOERS_DRIFT_CHECK_BUDGET, check)
        .await
        .unwrap_or_else(|_elapsed| {
            tracing::warn!(
                budget_secs = SUDOERS_DRIFT_CHECK_BUDGET.as_secs(),
                "sudoers self-verification exceeded its budget; drift not recorded"
            );
            false
        });
    if drift {
        host_info.features.get_or_insert_with(Vec::new).push(
            uptrakit_shared_types::host_features::SUDOERS_DRIFT
                .as_str()
                .to_string(),
        );
    }
}

/// Minimum interval between accepted update executions on a single agent.
pub const UPDATE_COOLDOWN: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct RuntimeAuditQueueForwarder {
    tx: tokio::sync::mpsc::UnboundedSender<RuntimeAuditEvent>,
}

impl RuntimeAuditQueueForwarder {
    fn new(tx: tokio::sync::mpsc::UnboundedSender<RuntimeAuditEvent>) -> Self {
        Self { tx }
    }
}

impl RuntimeAuditForwarder for RuntimeAuditQueueForwarder {
    fn forward(&self, event: &RuntimeAuditEvent) {
        if self.tx.send(event.clone()).is_err() {
            tracing::warn!(
                audit_action = %event.action,
                "dropping runtime audit event: forwarding queue is closed"
            );
        }
    }
}

fn audit_outcome_for_level(level: tracing::Level) -> &'static str {
    match level {
        tracing::Level::ERROR => "failed",
        tracing::Level::WARN => "denied",
        tracing::Level::INFO | tracing::Level::DEBUG | tracing::Level::TRACE => "success",
    }
}

fn runtime_audit_to_service_message(event: RuntimeAuditEvent) -> ServiceMessage {
    let details_json = Some(event.details.to_string());

    ServiceMessage::AuditEvent(AuditEventPayload {
        action_type: event.action.to_string(),
        tenant_id: None,
        target_type: None,
        target_id: None,
        target_display: None,
        outcome: audit_outcome_for_level(event.level).to_string(),
        details_json,
        request_id: None,
        correlation_id: None,
    })
}

/// Shared agent capability set for both standalone and embedded runners.
pub fn agent_capabilities() -> BTreeSet<Capability> {
    let mut caps = BTreeSet::new();
    caps.insert(Capability::SoftwareDiscovery);
    caps.insert(Capability::UpdateHooks);
    caps.insert(Capability::GracefulShutdown);
    #[cfg(feature = "interactive")]
    caps.insert(Capability::InteractiveUpdates);
    caps
}

/// Build the default local executor used by the standalone and embedded agent.
pub fn make_local_executor() -> Arc<dyn CommandExecutor> {
    let raw: Arc<dyn CommandExecutor> = Arc::new(LocalCommandExecutor);
    Arc::new(SudoAwareCommandExecutor::new(raw, SudoContext::default()))
}

/// Build a standard host runtime wrapping the given executor.
///
/// Used at every agent-core call site to convert `Arc<dyn CommandExecutor>`
/// into `Arc<dyn HostRuntime>` so that agent-ssh can later inject alternative
/// runtime implementations (e.g. `RouterOsHostRuntime`) for non-POSIX hosts.
fn make_standard_runtime(executor: Arc<dyn CommandExecutor>) -> Arc<dyn HostRuntime> {
    Arc::new(StandardHostRuntime::new(
        executor,
        HostCapabilities::default(),
    ))
}

/// Static configuration for [`AgentRuntime`].
pub struct AgentRuntimeConfig {
    executor: Arc<dyn CommandExecutor>,
    freeze_file_path: PathBuf,
    agent_version: String,
    audit_emitter: RuntimeAuditEmitter,
    /// Optional service-metadata provider injected by the embedded
    /// controller-standalone agent so discovery plugins can introspect the
    /// running controller binary.  Standalone agents leave this `None`.
    metadata_provider:
        Option<Arc<dyn uptrakit_plugin_infrastructure_core::ServiceMetadataProvider>>,
}

impl AgentRuntimeConfig {
    pub fn new(
        executor: Arc<dyn CommandExecutor>,
        freeze_file_path: PathBuf,
        agent_version: String,
    ) -> Self {
        Self::with_audit_emitter(
            executor,
            freeze_file_path,
            agent_version,
            RuntimeAuditEmitter::new(),
        )
    }

    pub fn with_audit_emitter(
        executor: Arc<dyn CommandExecutor>,
        freeze_file_path: PathBuf,
        agent_version: String,
        audit_emitter: RuntimeAuditEmitter,
    ) -> Self {
        Self {
            executor,
            freeze_file_path,
            agent_version,
            audit_emitter,
            metadata_provider: None,
        }
    }

    /// Set an optional service-metadata provider.
    ///
    /// Used by the embedded controller-standalone agent to inject
    /// `ControllerMetadataProvider` so the self-update discovery plugin can
    /// introspect the running controller binary.
    pub fn with_metadata_provider(
        mut self,
        provider: Arc<dyn uptrakit_plugin_infrastructure_core::ServiceMetadataProvider>,
    ) -> Self {
        self.metadata_provider = Some(provider);
        self
    }
}

/// Runtime events emitted by [`AgentRuntime::poll_event`].
pub enum AgentRuntimeEvent {
    Update(UpdateEvent),
    BackgroundResult(ServiceMessage),
}

/// Shared single-host agent runtime used by both standalone and embedded adapters.
pub struct AgentRuntime {
    runtime_instance_id: uuid::Uuid,
    machine_id: String,
    in_flight_update: Option<InFlightUpdate>,
    freeze_file_path: PathBuf,
    last_update_accepted: Option<Instant>,
    audit_emitter: RuntimeAuditEmitter,
    executor: Arc<dyn CommandExecutor>,
    drift_sources: Arc<dyn SudoersDriftSources>,
    audit_rx: tokio::sync::mpsc::UnboundedReceiver<RuntimeAuditEvent>,
    bg_rx: tokio::sync::mpsc::Receiver<ServiceMessage>,
    bg_tx: tokio::sync::mpsc::Sender<ServiceMessage>,
    bg_ops: BackgroundOps,
    pending_initial_report: Option<ReportHostsPayload>,
    agent_version: String,
    ctx: ConnectionContext,
}

impl AgentRuntime {
    pub fn new(config: AgentRuntimeConfig) -> Self {
        let AgentRuntimeConfig {
            executor,
            freeze_file_path,
            agent_version,
            audit_emitter,
            metadata_provider,
        } = config;
        let (audit_tx, audit_rx) = tokio::sync::mpsc::unbounded_channel();
        let forwarder: Arc<dyn RuntimeAuditForwarder> =
            Arc::new(RuntimeAuditQueueForwarder::new(audit_tx));
        let (bg_tx, bg_rx) = tokio::sync::mpsc::channel(32);
        Self {
            runtime_instance_id: uuid::Uuid::now_v7(),
            machine_id: String::new(),
            in_flight_update: None,
            freeze_file_path,
            last_update_accepted: None,
            audit_emitter: audit_emitter.with_additional_forwarder(forwarder),
            drift_sources: Arc::new(LiveSudoersDriftSources {
                executor: Arc::clone(&executor),
            }),
            executor,
            audit_rx,
            bg_rx,
            bg_tx,
            bg_ops: BackgroundOps::default(),
            pending_initial_report: None,
            agent_version,
            ctx: ConnectionContext {
                metadata_provider,
                ..ConnectionContext::default()
            },
        }
    }

    pub fn machine_id(&self) -> Option<&str> {
        if self.machine_id.is_empty() {
            None
        } else {
            Some(self.machine_id.as_str())
        }
    }

    pub async fn on_connected(
        &mut self,
        transport: &mut dyn ServiceTransport,
    ) -> Result<(), TransportError> {
        transport
            .transport_send(ServiceMessage::Register(
                RegisterPayload::new(agent_capabilities())
                    .with_runtime_instance_id(self.runtime_instance_id),
            ))
            .await?;

        if let Some(update) = self.in_flight_update.as_ref() {
            // Three-state derivation: `channels_rx.is_some()` means the
            // oneshot is still pending — promotion to a PTY may yet happen,
            // so intent is reported. `stdin_tx.is_some()` means the channels
            // already resolved and are live. Neither set means the receiver
            // resolved to an error (PTY never allocated) and was cleared —
            // report non-interactive. A plain `stdin_tx.is_some()` would
            // under-report during the pre-promotion window: the controller
            // unconditionally overwrites the persisted `interactive` flag
            // from replayed `UpdateStarted` on both the claim and replay
            // paths, so a reconnect landing before promotion would otherwise
            // permanently flip the DB/UI to non-interactive.
            #[cfg(feature = "interactive")]
            let interactive = update.stdin_tx.is_some() || update.channels_rx.is_some();
            #[cfg(not(feature = "interactive"))]
            let interactive = false;

            tracing::debug!(
                update_history_id = %update.update_history_id,
                "re-sending UpdateStarted on reconnect for in-flight update"
            );
            transport
                .transport_send_best_effort(ServiceMessage::UpdateStarted(
                    uptrakit_wire::UpdateStartedPayload {
                        update_history_id: update.update_history_id,
                        from_version: None,
                        interactive,
                    },
                ))
                .await;
        }

        let mut host_info =
            uptrakit_agent_core::host_info::collect_host_info(self.executor.as_ref()).await;
        record_sudoers_drift(
            &mut host_info,
            detect_sudoers_drift(self.executor.as_ref(), self.drift_sources.as_ref()),
        )
        .await;
        self.machine_id = host_info.machine_id.clone();
        self.pending_initial_report = Some(ReportHostsPayload {
            hosts: vec![host_info],
            agent_version: self.agent_version.clone(),
            capabilities: agent_capabilities(),
        });

        Ok(())
    }

    pub async fn send_pending_initial_report(
        &mut self,
        transport: &mut dyn ServiceTransport,
    ) -> Result<bool, TransportError> {
        let Some(payload) = self.pending_initial_report.take() else {
            return Ok(false);
        };

        transport
            .transport_send_auto_paginate(ServiceMessage::ReportHosts(payload))
            .await?;
        Ok(true)
    }

    pub async fn handle_controller_message(
        &mut self,
        msg: ControllerMessage,
        transport: &mut dyn ServiceTransport,
    ) {
        match msg {
            ControllerMessage::CheckVersions(payload)
                if self.machine_id_matches("CheckVersions", &payload.host_machine_id) =>
            {
                let runtime = make_standard_runtime(Arc::clone(&self.executor));
                let ctx = self.ctx.clone();
                let host_machine_id = payload.host_machine_id.clone();
                let items = payload
                    .assignments
                    .iter()
                    .map(|a| a.software_item_id)
                    .collect();
                spawn_background_guarded(
                    &self.bg_ops,
                    &host_machine_id,
                    BgOpKind::CheckVersions,
                    VERSION_CHECK_OP_TIMEOUT,
                    Some(items),
                    &self.bg_tx,
                    async move { uptrakit_agent_core::run_check_versions(payload, runtime, &ctx).await },
                );
            }
            ControllerMessage::ExecuteUpdate(payload) => {
                let allowed = self.machine_id_matches("ExecuteUpdate", &payload.host_machine_id)
                    && !self.execution_frozen("ExecuteUpdate").await
                    && self.accept_update_execution("ExecuteUpdate");
                if allowed {
                    uptrakit_agent_core::handle_execute_update(
                        *payload,
                        make_standard_runtime(Arc::clone(&self.executor)),
                        &mut self.in_flight_update,
                        transport,
                        &self.ctx,
                    )
                    .await;
                }
            }
            ControllerMessage::DiscoverSoftware(payload)
                if self.machine_id_matches("DiscoverSoftware", &payload.host_machine_id) =>
            {
                let runtime = make_standard_runtime(Arc::clone(&self.executor));
                let ctx = self.ctx.clone();
                let host_machine_id = payload.host_machine_id.clone();
                spawn_background_guarded(
                    &self.bg_ops,
                    &host_machine_id,
                    BgOpKind::Discovery,
                    DISCOVERY_OP_TIMEOUT,
                    None,
                    &self.bg_tx,
                    async move {
                        uptrakit_agent_core::run_discover_software(payload, runtime, &ctx).await
                    },
                );
            }
            ControllerMessage::ExecuteBatchUpdate(payload) => {
                let allowed = self
                    .machine_id_matches("ExecuteBatchUpdate", &payload.host_machine_id)
                    && !self.execution_frozen("ExecuteBatchUpdate").await
                    && self.accept_update_execution("ExecuteBatchUpdate");
                if allowed {
                    let runtime = make_standard_runtime(Arc::clone(&self.executor));
                    let ctx = self.ctx.clone();
                    // Deliberately unguarded: updates have their own overlap
                    // protection via `update_history` (see AGENTS.md invariant 9).
                    spawn_background(&self.bg_tx, async move {
                        uptrakit_agent_core::run_execute_batch_update(*payload, runtime, &ctx).await
                    });
                }
            }
            ControllerMessage::SetUpdateFreeze(payload) => {
                handle_set_update_freeze(&self.freeze_file_path, payload, &self.audit_emitter)
                    .await;
            }
            ControllerMessage::TestPluginConfig(payload)
                if self.machine_id_matches("TestPluginConfig", &payload.host_machine_id) =>
            {
                let executor = Arc::clone(&self.executor);
                // Request/response with its own correlator and in-op deadline —
                // outside the guard (2026-08-22 spec amendment).
                spawn_background(&self.bg_tx, async move {
                    uptrakit_agent_core::config_test::run_config_test(payload, executor).await
                });
            }
            #[cfg(feature = "interactive")]
            ControllerMessage::UpdateStdinData(payload) => {
                handle_update_stdin_data(payload, &self.in_flight_update);
            }
            _ => {}
        }
        self.drain_audit_events(transport).await;
    }

    pub async fn poll_event(&mut self) -> AgentRuntimeEvent {
        tokio::select! {
            biased;
            event = poll_in_flight_update(&mut self.in_flight_update) => {
                AgentRuntimeEvent::Update(event)
            }
            Some(msg) = self.bg_rx.recv() => {
                AgentRuntimeEvent::BackgroundResult(msg)
            }
        }
    }

    pub async fn handle_event(
        &mut self,
        event: AgentRuntimeEvent,
        transport: &mut dyn ServiceTransport,
    ) -> Option<uptrakit_agent_core::LoopOutcome> {
        let mut outcome = None;
        match event {
            AgentRuntimeEvent::Update(UpdateEvent::Output(output_msg)) => {
                let Some(update) = self.in_flight_update.as_ref() else {
                    tracing::error!("received update output but no in-flight update exists");
                    self.drain_audit_events(transport).await;
                    return outcome;
                };
                send_update_output(transport, update.update_history_id, output_msg).await;
            }
            AgentRuntimeEvent::Update(UpdateEvent::Completed(result)) => {
                let Some(mut update) = self.in_flight_update.take() else {
                    tracing::error!("received update completion but no in-flight update exists");
                    self.drain_audit_events(transport).await;
                    return outcome;
                };
                // Drain any pending early result that arrived in the same poll
                // batch as Completed (the select! arms are biased in our
                // favour but the channel may still hold a queued message).
                while let Ok(early) = update.early_result_rx.try_recv() {
                    if !update.early_sent {
                        if let Err(error) = transport
                            .transport_send(uptrakit_wire::ServiceMessage::UpdateResult(early))
                            .await
                        {
                            tracing::error!(
                                error = %error,
                                "failed to send drained early update result"
                            );
                            outcome = Some(uptrakit_agent_core::LoopOutcome::Disconnected);
                        }
                        // Mark sent even on transport failure — recovery is delegated to
                        // AwaitingRestartExecutor (Task 12), which polls version via detect_version.
                        update.early_sent = true;
                    }
                }
                if !update.early_sent {
                    if let Err(error) =
                        send_update_result(transport, update.update_history_id, result).await
                    {
                        tracing::error!(error = %error, "failed to send update result");
                        outcome = Some(uptrakit_agent_core::LoopOutcome::Disconnected);
                    }
                } else {
                    tracing::debug!(
                        update_id = %update.update_history_id,
                        "skipping final UpdateResult; early result already sent"
                    );
                }
            }
            AgentRuntimeEvent::Update(UpdateEvent::EarlyResult(early_payload)) => {
                if let Some(update) = self.in_flight_update.as_mut() {
                    if !update.early_sent {
                        if let Err(error) = transport
                            .transport_send(uptrakit_wire::ServiceMessage::UpdateResult(
                                early_payload,
                            ))
                            .await
                        {
                            tracing::error!(
                                error = %error,
                                "failed to send early update result"
                            );
                            outcome = Some(uptrakit_agent_core::LoopOutcome::Disconnected);
                        }
                        // Mark sent even on transport failure — recovery is delegated to
                        // AwaitingRestartExecutor (Task 12), which polls version via detect_version.
                        update.early_sent = true;
                    }
                } else {
                    tracing::warn!("received early update result but no in-flight update exists");
                }
            }
            AgentRuntimeEvent::Update(UpdateEvent::Attention(update_history_id)) => {
                #[cfg(feature = "interactive")]
                {
                    transport
                        .transport_send_best_effort(ServiceMessage::StdinAttention(
                            uptrakit_wire::StdinAttentionPayload::new(update_history_id),
                        ))
                        .await;
                }
                #[cfg(not(feature = "interactive"))]
                {
                    let _ = update_history_id;
                }
            }
            #[cfg(feature = "interactive")]
            AgentRuntimeEvent::Update(UpdateEvent::InteractiveChannelsResolved(Ok((
                stdin_tx,
                signal_tx,
                attention_rx,
            )))) => {
                if let Some(update) = self.in_flight_update.as_mut() {
                    update.stdin_tx = Some(stdin_tx);
                    update.signal_tx = Some(signal_tx);
                    update.attention_rx = Some(attention_rx);
                }
            }
            #[cfg(feature = "interactive")]
            AgentRuntimeEvent::Update(UpdateEvent::InteractiveChannelsResolved(Err(_))) => {
                if let Some(update) = self.in_flight_update.as_ref() {
                    tracing::warn!(
                        update_history_id = %update.update_history_id,
                        "interactive update ended without PTY promotion; stdin/signal channels unavailable"
                    );
                }
            }
            AgentRuntimeEvent::BackgroundResult(msg) => {
                outcome = send_background_result(transport, msg).await;
            }
        }
        self.drain_audit_events(transport).await;
        outcome
    }

    pub async fn drain_background_results(&mut self, transport: &mut dyn ServiceTransport) {
        while let Ok(msg) = self.bg_rx.try_recv() {
            transport.transport_send_best_effort(msg).await;
        }
        self.drain_audit_events(transport).await;
    }

    pub async fn shutdown(
        &mut self,
        transport: &mut dyn ServiceTransport,
        shutdown_timeout: Duration,
        disconnect_reason: DisconnectReason,
        outcome: uptrakit_agent_core::LoopOutcome,
    ) -> uptrakit_agent_core::LoopOutcome {
        self.drain_background_results(transport).await;
        handle_graceful_shutdown(
            transport,
            self.in_flight_update.take(),
            shutdown_timeout,
            disconnect_reason,
            outcome,
        )
        .await
    }

    fn machine_id_matches(&self, message_name: &str, host_machine_id: &str) -> bool {
        if host_machine_id == self.machine_id {
            return true;
        }

        self.audit_emitter.machine_id_validate(
            message_name,
            &self.machine_id,
            host_machine_id,
            false,
        );
        false
    }

    async fn execution_frozen(&self, message_name: &str) -> bool {
        if !is_frozen(&self.freeze_file_path).await {
            return false;
        }

        self.audit_emitter.update_gate(
            message_name,
            "freeze",
            None,
            Some(&self.freeze_file_path),
            None,
            None,
        );
        true
    }

    fn accept_update_execution(&mut self, message_name: &str) -> bool {
        if let Some(last) = self.last_update_accepted
            && last.elapsed() < UPDATE_COOLDOWN
        {
            self.audit_emitter.update_gate(
                message_name,
                "cooldown",
                None,
                Some(&self.freeze_file_path),
                Some(UPDATE_COOLDOWN.as_secs()),
                Some(last.elapsed().as_millis() as u64),
            );
            return false;
        }

        self.last_update_accepted = Some(Instant::now());
        true
    }

    async fn drain_audit_events(&mut self, transport: &mut dyn ServiceTransport) {
        while let Ok(event) = self.audit_rx.try_recv() {
            transport
                .transport_send_best_effort(runtime_audit_to_service_message(event))
                .await;
        }
    }
}

async fn is_frozen(freeze_file_path: &Path) -> bool {
    tokio::fs::try_exists(freeze_file_path)
        .await
        .unwrap_or(false)
}

async fn handle_set_update_freeze(
    freeze_file_path: &Path,
    payload: SetUpdateFreezePayload,
    audit_emitter: &RuntimeAuditEmitter,
) {
    let reason = payload.reason.as_deref().unwrap_or("(no reason given)");
    if payload.enabled {
        if let Some(parent) = freeze_file_path.parent()
            && let Err(error) = tokio::fs::create_dir_all(parent).await
        {
            tracing::error!(
                freeze_file = %freeze_file_path.display(),
                error = %error,
                "failed to create freeze file directory"
            );
            emit_update_freeze_apply_failure(
                audit_emitter,
                freeze_file_path,
                true,
                reason,
                "create_directory",
                &error,
            );
            return;
        }
        match tokio::fs::write(freeze_file_path, "").await {
            Ok(()) => {
                audit_emitter.update_freeze_apply(freeze_file_path, true, reason);
            }
            Err(error) => {
                tracing::error!(
                    freeze_file = %freeze_file_path.display(),
                    error = %error,
                    "failed to create freeze file"
                );
                emit_update_freeze_apply_failure(
                    audit_emitter,
                    freeze_file_path,
                    true,
                    reason,
                    "write_file",
                    &error,
                );
            }
        }
    } else {
        match tokio::fs::remove_file(freeze_file_path).await {
            Ok(()) => {
                audit_emitter.update_freeze_apply(freeze_file_path, false, reason);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                tracing::debug!(
                    freeze_file = %freeze_file_path.display(),
                    "freeze file did not exist; no action taken"
                );
            }
            Err(error) => {
                tracing::error!(
                    freeze_file = %freeze_file_path.display(),
                    error = %error,
                    "failed to remove freeze file"
                );
                emit_update_freeze_apply_failure(
                    audit_emitter,
                    freeze_file_path,
                    false,
                    reason,
                    "remove_file",
                    &error,
                );
            }
        }
    }
}

fn emit_update_freeze_apply_failure(
    audit_emitter: &RuntimeAuditEmitter,
    freeze_file_path: &Path,
    enabled: bool,
    reason: &str,
    operation: &str,
    error: &std::io::Error,
) {
    let details = format!(
        "enabled={enabled} freeze_file={} reason={reason} operation={operation} error={error}",
        freeze_file_path.display()
    );
    audit_emitter.emit(
        uptrakit_audit_log::AuditActionType::SYSTEM_SERVICE_UPDATE_FREEZE_APPLY,
        tracing::Level::ERROR,
        details.into(),
    );
}

async fn poll_in_flight_update(in_flight_update: &mut Option<InFlightUpdate>) -> UpdateEvent {
    let Some(update) = in_flight_update else {
        return std::future::pending().await;
    };

    #[cfg(feature = "interactive")]
    let mut attention_rx = update.attention_rx.take();
    #[cfg(feature = "interactive")]
    let mut channels_rx = update.channels_rx.take();
    #[cfg(feature = "interactive")]
    let update_history_id = update.update_history_id;

    #[cfg(feature = "interactive")]
    let event = tokio::select! {
        biased;
        Some(early) = update.early_result_rx.recv() => UpdateEvent::EarlyResult(early),
        Some(output_msg) = update.output_rx.recv() => UpdateEvent::Output(output_msg),
        Some(()) = recv_attention_rx(&mut attention_rx) => UpdateEvent::Attention(update_history_id),
        resolved = recv_channels_rx(&mut channels_rx) => {
            channels_rx = None;
            UpdateEvent::InteractiveChannelsResolved(resolved)
        }
        result = &mut update.handle => UpdateEvent::Completed(result),
    };

    #[cfg(not(feature = "interactive"))]
    let event = tokio::select! {
        biased;
        Some(early) = update.early_result_rx.recv() => UpdateEvent::EarlyResult(early),
        Some(output_msg) = update.output_rx.recv() => UpdateEvent::Output(output_msg),
        result = &mut update.handle => UpdateEvent::Completed(result),
    };

    #[cfg(feature = "interactive")]
    {
        update.attention_rx = attention_rx;
        update.channels_rx = channels_rx;
    }

    event
}

#[cfg(feature = "interactive")]
async fn recv_attention_rx(
    attention_rx: &mut Option<tokio::sync::mpsc::Receiver<()>>,
) -> Option<()> {
    if let Some(rx) = attention_rx {
        return rx.recv().await;
    }
    std::future::pending().await
}

#[cfg(feature = "interactive")]
async fn recv_channels_rx(
    channels_rx: &mut Option<
        tokio::sync::oneshot::Receiver<uptrakit_agent_core::update::InteractiveChannels>,
    >,
) -> std::result::Result<
    uptrakit_agent_core::update::InteractiveChannels,
    tokio::sync::oneshot::error::RecvError,
> {
    match channels_rx {
        Some(rx) => rx.await,
        None => std::future::pending().await,
    }
}

#[cfg(feature = "interactive")]
fn handle_update_stdin_data(
    payload: uptrakit_wire::UpdateStdinDataPayload,
    in_flight_update: &Option<InFlightUpdate>,
) {
    let Some(update) = in_flight_update else {
        tracing::debug!(
            update_id = %payload.update_history_id,
            "received UpdateStdinData but no in-flight update exists; ignoring"
        );
        return;
    };
    if update.update_history_id != payload.update_history_id {
        tracing::debug!(
            expected = %update.update_history_id,
            received = %payload.update_history_id,
            "UpdateStdinData update_history_id mismatch; ignoring"
        );
        return;
    }

    if let Some(signal) = payload.signal {
        if let Some(signal_tx) = update.signal_tx.as_ref() {
            if signal_tx.try_send(signal).is_err() {
                tracing::warn!("signal channel full or closed; dropping signal {signal}");
            }
        } else {
            tracing::debug!("signal_tx not available for this update; ignoring signal");
        }
    } else if let Some(stdin_tx) = update.stdin_tx.as_ref() {
        use base64::Engine as _;
        match base64::engine::general_purpose::STANDARD.decode(&payload.data) {
            Ok(bytes) => {
                if stdin_tx.try_send(bytes).is_err() {
                    tracing::warn!("stdin channel full or closed; dropping stdin data");
                }
            }
            Err(error) => {
                tracing::warn!(error = %error, "failed to decode base64 stdin data");
            }
        }
    } else {
        tracing::debug!("stdin_tx not available for this update; ignoring stdin data");
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use parking_lot::Mutex;

    use serde_json::json;
    use uptrakit_audit_log::{RuntimeAuditEmitter, RuntimeAuditEvent, RuntimeAuditForwarder};
    use uptrakit_command::{NoopCommandExecutor, RemoteCommandResult};
    use uptrakit_service_sdk::test_support::MockTransport;
    use uptrakit_wire::CheckVersionsPayload;

    use super::*;

    fn runtime_config(
        freeze_file_path: PathBuf,
        audit_emitter: RuntimeAuditEmitter,
    ) -> AgentRuntimeConfig {
        AgentRuntimeConfig::with_audit_emitter(
            Arc::new(NoopCommandExecutor),
            freeze_file_path,
            "test-agent-version".to_string(),
            audit_emitter,
        )
    }

    fn forwarded_audit_events(transport: &MockTransport) -> Vec<uptrakit_wire::AuditEventPayload> {
        transport
            .send_log()
            .iter()
            .filter_map(|message| match message {
                ServiceMessage::AuditEvent(payload) => Some(payload.clone()),
                _ => None,
            })
            .collect()
    }

    #[derive(Default)]
    struct RecordingForwarder {
        events: Mutex<Vec<RuntimeAuditEvent>>,
    }

    impl RecordingForwarder {
        fn events(&self) -> Vec<RuntimeAuditEvent> {
            self.events.lock().clone()
        }
    }

    impl RuntimeAuditForwarder for RecordingForwarder {
        fn forward(&self, event: &RuntimeAuditEvent) {
            self.events.lock().push(event.clone());
        }
    }

    // ── connect-time sudoers drift check ─────────────────────────────────

    /// What a scripted fake answers for a matching command.
    enum Reply {
        Run(RemoteCommandResult),
        FailToExecute,
    }

    /// [`uptrakit_command::RemoteExecutor`] fake: first rule whose needle is
    /// contained in the command wins; unmatched commands exit 1 silently.
    struct FakeResolver {
        rules: Vec<(&'static str, Reply)>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeResolver {
        fn new(rules: Vec<(&'static str, Reply)>) -> Self {
            Self {
                rules,
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    fn remote_ok(stdout: &str) -> Reply {
        Reply::Run(RemoteCommandResult {
            stdout: stdout.to_string(),
            stderr: String::new(),
            exit_code: 0,
        })
    }

    #[async_trait::async_trait]
    impl uptrakit_command::RemoteExecutor for FakeResolver {
        async fn exec_command(
            &self,
            command: &str,
        ) -> uptrakit_command::Result<RemoteCommandResult> {
            self.calls.lock().push(command.to_string());
            match self
                .rules
                .iter()
                .find(|(needle, _)| command.contains(needle))
            {
                Some((_, Reply::Run(result))) => Ok(result.clone()),
                Some((_, Reply::FailToExecute)) => {
                    Err(rootcause::report!(uptrakit_command::CommandError::TimedOut))
                }
                None => Ok(RemoteCommandResult {
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: 1,
                }),
            }
        }
    }

    /// [`CommandExecutor`] fake answering `execute_quiet` with one canned
    /// result and recording every spec.
    struct FakeSudoList {
        reply: Option<uptrakit_command::CommandOutput>,
        specs: Mutex<Vec<CommandSpec>>,
    }

    impl FakeSudoList {
        fn answering(output: &str, exit_code: i32) -> Self {
            Self {
                reply: Some(uptrakit_command::CommandOutput {
                    output: output.to_string(),
                    exit_code,
                }),
                specs: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait::async_trait]
    impl CommandExecutor for FakeSudoList {
        async fn execute(
            &self,
            spec: &CommandSpec,
            _output_tx: &tokio::sync::mpsc::Sender<uptrakit_command::UpdateOutputLine>,
        ) -> uptrakit_command::Result<uptrakit_command::CommandOutput> {
            self.execute_quiet(spec).await
        }

        async fn execute_quiet(
            &self,
            spec: &CommandSpec,
        ) -> uptrakit_command::Result<uptrakit_command::CommandOutput> {
            self.specs.lock().push(spec.clone());
            match self.reply.clone() {
                None => rootcause::bail!(uptrakit_command::CommandError::TimedOut),
                // Like the real executor: a non-zero exit is an error.
                Some(output) if output.exit_code != 0 => {
                    rootcause::bail!(uptrakit_command::CommandError::CommandFailed(
                        output.exit_code
                    ))
                }
                Some(output) => Ok(output),
            }
        }
    }

    fn non_root_resolver(command_v_stdout: &str) -> FakeResolver {
        FakeResolver::new(vec![
            ("id -u", remote_ok("1000\n")),
            ("env LC_ALL=C sudo -V", remote_ok("Sudo version 1.9.13p3\n")),
            ("command -v", remote_ok(command_v_stdout)),
        ])
    }

    fn apt_update_entries() -> Vec<SudoCommandEntry> {
        vec![
            SudoCommandEntry::new("apt-get", "Refresh the APT package index")
                .with_args_suffix("update *"),
        ]
    }

    const MATCHING_GRANTS: &str = "    (root) NOPASSWD: /usr/bin/apt-get update *\n";

    async fn drift(
        executor: &FakeSudoList,
        resolver: &FakeResolver,
        entries: Vec<SudoCommandEntry>,
    ) -> bool {
        check_sudoers_drift(executor, resolver, async move || entries).await
    }

    #[tokio::test]
    async fn drift_check_skips_a_root_agent_without_listing_sudo() {
        let resolver = FakeResolver::new(vec![("id -u", remote_ok("0\n"))]);
        let executor = FakeSudoList::answering("", 0);
        assert!(!drift(&executor, &resolver, apt_update_entries()).await);
        assert!(executor.specs.lock().is_empty());
        // A root agent stops at the identity probe: no `sudo -V`, no path lookup.
        assert_eq!(resolver.calls.lock().len(), 1);
    }

    #[tokio::test]
    async fn drift_check_treats_an_unanswerable_id_probe_as_root() {
        let resolver = FakeResolver::new(vec![("id -u", Reply::FailToExecute)]);
        let executor = FakeSudoList::answering("", 0);
        assert!(!drift(&executor, &resolver, apt_update_entries()).await);
        assert!(executor.specs.lock().is_empty());
    }

    #[tokio::test]
    async fn drift_check_lists_sudo_with_exactly_n_and_l() {
        let resolver = non_root_resolver("/usr/bin/apt-get\n");
        let executor = FakeSudoList::answering(MATCHING_GRANTS, 0);
        drift(&executor, &resolver, apt_update_entries()).await;
        let specs = executor.specs.lock();
        assert_eq!(specs.len(), 1);
        let exec = match &specs[0].mode {
            uptrakit_command::CommandMode::Exec { program, args } => {
                Some((program.clone(), args.clone()))
            }
            _ => None,
        };
        assert_eq!(
            exec,
            Some(("sudo".to_string(), vec!["-n".to_string(), "-l".to_string()]))
        );
    }

    /// Non-zero exit: no passwordless sudo. There is nothing to verify, and a
    /// host in this normal state must not log a warning on every connect.
    #[tracing_test::traced_test]
    #[tokio::test]
    async fn drift_check_is_silent_without_passwordless_sudo() {
        let resolver = non_root_resolver("/usr/bin/apt-get\n");
        let executor = FakeSudoList::answering("sudo: a password is required", 1);
        assert!(!drift(&executor, &resolver, apt_update_entries()).await);
        assert_eq!(executor.specs.lock().len(), 1);
        assert!(!logs_contain("WARN"));
    }

    #[test]
    fn missing_sudo_is_no_passwordless_sudo_but_a_broken_one_is_an_error() {
        let spawn = |kind| CommandError::CommandSpawn(std::io::Error::from(kind));
        assert!(has_no_passwordless_sudo(&CommandError::CommandFailed(1)));
        assert!(has_no_passwordless_sudo(&spawn(
            std::io::ErrorKind::NotFound
        )));
        assert!(!has_no_passwordless_sudo(&spawn(
            std::io::ErrorKind::PermissionDenied
        )));
        assert!(!has_no_passwordless_sudo(&CommandError::TimedOut));
    }

    /// A `sudo -n -l` that cannot run is no drift either, but it is logged.
    #[tracing_test::traced_test]
    #[tokio::test]
    async fn drift_check_warns_when_sudo_list_cannot_run() {
        let resolver = non_root_resolver("/usr/bin/apt-get\n");
        let executor = FakeSudoList {
            reply: None,
            specs: Mutex::new(Vec::new()),
        };
        assert!(!drift(&executor, &resolver, apt_update_entries()).await);
        assert!(logs_contain("`sudo -n -l` failed to run"));
    }

    #[tracing_test::traced_test]
    #[tokio::test]
    async fn drift_check_is_false_when_grants_match_and_true_when_they_diverge() {
        let resolver = non_root_resolver("/usr/bin/apt-get\n");
        let matching = FakeSudoList::answering(MATCHING_GRANTS, 0);
        assert!(!drift(&matching, &resolver, apt_update_entries()).await);
        assert!(!logs_contain("sudoers drift"));

        // The declared entries reach the comparison: with only an unrelated grant listed,
        // the declared `apt-get update *` is missing.
        let diverging = FakeSudoList::answering("    (root) NOPASSWD: /usr/bin/other\n", 0);
        assert!(drift(&diverging, &resolver, apt_update_entries()).await);
        assert!(logs_contain(
            "missing_commands=[\"/usr/bin/apt-get update *\"] missing_timeouts=[]"
        ));

        // A grant without its root time limit is named in the other field.
        let limited = apt_update_entries()
            .into_iter()
            .map(|entry| {
                entry.with_root_backstop(uptrakit_plugin_infrastructure_core::SUDO_REFRESH_BACKSTOP)
            })
            .collect();
        assert!(drift(&matching, &resolver, limited).await);
        assert!(logs_contain(
            "missing_commands=[] missing_timeouts=[\"/usr/bin/apt-get update *\"]"
        ));

        // With nothing declared there is nothing to diverge from.
        assert!(!drift(&diverging, &resolver, Vec::new()).await);
    }

    #[tokio::test]
    async fn drift_check_is_false_when_verification_errors() {
        let resolver = FakeResolver::new(vec![
            ("id -u", remote_ok("1000\n")),
            ("env LC_ALL=C sudo -V", remote_ok("Sudo version 1.9.13p3\n")),
            ("command -v", Reply::FailToExecute),
        ]);
        let executor = FakeSudoList::answering("", 0);
        assert!(!drift(&executor, &resolver, apt_update_entries()).await);
    }

    /// Fake [`SudoersDriftSources`]: a scripted resolver and a fixed entry list.
    struct FakeDriftSources {
        resolver: FakeResolver,
        entries: fn() -> Vec<SudoCommandEntry>,
    }

    #[async_trait::async_trait]
    impl SudoersDriftSources for FakeDriftSources {
        fn resolver(&self) -> &dyn uptrakit_command::RemoteExecutor {
            &self.resolver
        }

        async fn declared_entries(&self) -> Vec<SudoCommandEntry> {
            (self.entries)()
        }
    }

    /// Connect a runtime whose `sudo -n -l` reply is `grants` and whose drift
    /// sources are a non-root resolver plus the apt-get entry, then return
    /// the features of the initial host report.
    async fn connected_features(grants: &str) -> Vec<String> {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = AgentRuntimeConfig::new(
            Arc::new(FakeSudoList::answering(grants, 0)),
            temp.path().join("update-freeze"),
            "test-agent-version".to_string(),
        );
        let mut runtime = AgentRuntime::new(config);
        runtime.drift_sources = Arc::new(FakeDriftSources {
            resolver: non_root_resolver("/usr/bin/apt-get\n"),
            entries: apt_update_entries,
        });
        let mut transport = MockTransport::new();
        runtime
            .on_connected(&mut transport)
            .await
            .expect("connect should succeed");
        let report = runtime
            .pending_initial_report
            .take()
            .expect("initial report is queued on connect");
        report
            .hosts
            .into_iter()
            .next()
            .and_then(|host| host.features)
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn on_connected_records_sudoers_drift_when_a_declared_grant_is_missing() {
        let features = connected_features("    (root) NOPASSWD: /usr/bin/other\n").await;
        assert!(
            features.iter().any(|f| f == "sudoers_drift"),
            "missing grant must record sudoers_drift, got {features:?}"
        );
    }

    #[tokio::test]
    async fn on_connected_records_no_drift_when_grants_match() {
        let features = connected_features(MATCHING_GRANTS).await;
        assert!(
            !features.iter().any(|f| f == "sudoers_drift"),
            "matching grants must not record sudoers_drift, got {features:?}"
        );
    }

    #[test]
    fn declared_entries_are_the_union_across_plugins() {
        let flattened = flatten_declared_entries(vec![
            (
                uptrakit_shared_types::PluginTypeId::from_static("apt"),
                apt_update_entries(),
            ),
            (
                uptrakit_shared_types::PluginTypeId::from_static("npm"),
                vec![SudoCommandEntry::new("npm", "Install npm packages")],
            ),
        ]);
        let commands: Vec<&str> = flattened.iter().map(|e| e.command.as_str()).collect();
        assert_eq!(commands, ["apt-get", "npm"]);
        assert!(flatten_declared_entries(Vec::new()).is_empty());
    }

    /// The live sources feed the real plugin catalog through the runtime's
    /// own executor: the compatibility probes land on it, and the apt
    /// plugin's declared refresh entry comes back.
    #[tokio::test]
    async fn live_sources_declare_apt_entries_probed_through_the_runtime_executor() {
        let temp = tempfile::tempdir().expect("tempdir");
        let executor = Arc::new(FakeSudoList::answering("", 0));
        let runtime = AgentRuntime::new(AgentRuntimeConfig::new(
            Arc::clone(&executor) as Arc<dyn CommandExecutor>,
            temp.path().join("update-freeze"),
            "test-agent-version".to_string(),
        ));
        let entries = runtime.drift_sources.declared_entries().await;
        // The apt plugin declares (package-managers/apt plugin.rs) an
        // `apt-get` refresh entry restricted to `update *`.
        assert!(
            entries.iter().any(|e| e.command == "apt-get"
                && e.explanation == "Refresh the APT package index"
                && e.args_suffix.as_deref() == Some("update *")),
            "apt refresh entry missing among {} declared entries",
            entries.len()
        );
        assert!(
            !executor.specs.lock().is_empty(),
            "compatibility probes must run through the runtime executor"
        );
    }

    #[test]
    fn declared_entries_keep_every_entry_of_a_plugin() {
        let flattened = flatten_declared_entries(vec![(
            uptrakit_shared_types::PluginTypeId::from_static("apt"),
            vec![
                SudoCommandEntry::new("apt-get", "Refresh the APT package index")
                    .with_args_suffix("update *"),
                SudoCommandEntry::new("apt-get", "Install or upgrade an APT package")
                    .with_args_suffix("install *"),
            ],
        )]);
        let suffixes: Vec<Option<&str>> =
            flattened.iter().map(|e| e.args_suffix.as_deref()).collect();
        assert_eq!(suffixes, [Some("update *"), Some("install *")]);
    }

    #[tracing_test::traced_test]
    #[tokio::test]
    async fn drift_is_warn_logged() {
        let resolver = non_root_resolver("/usr/bin/apt-get\n");
        let diverging = FakeSudoList::answering("    (root) NOPASSWD: /usr/bin/other\n", 0);
        assert!(drift(&diverging, &resolver, apt_update_entries()).await);
        logs_assert(|lines: &[&str]| {
            let found = lines.iter().any(|line| {
                line.contains("WARN")
                    && line.contains(
                        "sudoers drift: live grants diverge from declared plugin sudo entries",
                    )
            });
            if found {
                Ok(())
            } else {
                Err("no drift WARN event emitted".to_owned())
            }
        });
    }

    fn host_info_with(features: Option<Vec<String>>) -> HostInfo {
        HostInfo {
            machine_id: "test-machine".to_string(),
            os_type: None,
            os_version: None,
            architecture: None,
            hostname: None,
            ip_address: None,
            agent_host_id: None,
            features,
        }
    }

    async fn check_after(delay: Duration, result: bool) -> bool {
        tokio::time::sleep(delay).await;
        result
    }

    #[tokio::test(start_paused = true)]
    async fn drift_is_recorded_as_exactly_the_sudoers_drift_feature() {
        let mut info = host_info_with(Some(vec!["other".to_string()]));
        record_sudoers_drift(&mut info, async { true }).await;
        assert_eq!(
            info.features,
            Some(vec!["other".to_string(), "sudoers_drift".to_string()])
        );
        let mut info = host_info_with(None);
        record_sudoers_drift(&mut info, async { true }).await;
        assert_eq!(info.features, Some(vec!["sudoers_drift".to_string()]));
    }

    #[tokio::test(start_paused = true)]
    async fn no_drift_pushes_no_feature() {
        let mut info = host_info_with(Some(vec!["other".to_string()]));
        record_sudoers_drift(&mut info, async { false }).await;
        assert_eq!(info.features, Some(vec!["other".to_string()]));
    }

    #[tokio::test(start_paused = true)]
    async fn drift_check_budget_is_thirty_seconds() {
        let budget = Duration::from_secs(30);
        let mut info = host_info_with(None);
        record_sudoers_drift(
            &mut info,
            check_after(budget - Duration::from_millis(1), true),
        )
        .await;
        assert_eq!(info.features, Some(vec!["sudoers_drift".to_string()]));

        let mut info = host_info_with(None);
        record_sudoers_drift(
            &mut info,
            check_after(budget + Duration::from_millis(1), true),
        )
        .await;
        assert_eq!(
            info.features, None,
            "a check past the budget records nothing"
        );
    }

    #[tokio::test]
    async fn reconnect_replays_update_started_for_existing_in_flight_update() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut runtime = AgentRuntime::new(runtime_config(
            temp.path().join("update-freeze"),
            RuntimeAuditEmitter::new(),
        ));

        let update_history_id = uuid::Uuid::now_v7();
        let (_output_tx, output_rx) = tokio::sync::mpsc::channel(1);
        let (_early_tx, early_result_rx) = tokio::sync::mpsc::unbounded_channel();
        runtime.in_flight_update = Some(InFlightUpdate {
            update_history_id,
            handle: tokio::spawn(async {
                std::future::pending::<uptrakit_agent_core::update::UpdateExecutionResult>().await
            }),
            output_rx,
            early_result_rx,
            early_sent: false,
            #[cfg(feature = "interactive")]
            stdin_tx: None,
            #[cfg(feature = "interactive")]
            signal_tx: None,
            #[cfg(feature = "interactive")]
            attention_rx: None,
            #[cfg(feature = "interactive")]
            channels_rx: None,
        });

        let mut transport = MockTransport::new();
        runtime
            .on_connected(&mut transport)
            .await
            .expect("connect should succeed");

        let replay_msg = transport
            .send_log()
            .iter()
            .find_map(|msg| match msg {
                ServiceMessage::UpdateStarted(payload) => Some(payload),
                _ => None,
            })
            .expect("expected UpdateStarted replay after reconnect");

        assert_eq!(replay_msg.update_history_id, update_history_id);
        assert!(!replay_msg.interactive);

        if let Some(update) = runtime.in_flight_update.take() {
            update.handle.abort();
        }
    }

    #[cfg(feature = "interactive")]
    #[tokio::test]
    async fn reconnect_replays_interactive_intent_while_channels_rx_still_pending() {
        // Three-state derivation regression test: during the pre-promotion
        // window (detect + pre-hooks), `stdin_tx` is still `None` but
        // `channels_rx` is `Some` (the oneshot hasn't resolved yet). A
        // reconnect landing in this window must still report `interactive:
        // true`, since the controller unconditionally overwrites the
        // persisted flag from replayed `UpdateStarted` on both the claim and
        // replay paths — under-reporting here would permanently flip the
        // DB/UI to non-interactive even though promotion may still happen.
        let temp = tempfile::tempdir().expect("tempdir");
        let mut runtime = AgentRuntime::new(runtime_config(
            temp.path().join("update-freeze"),
            RuntimeAuditEmitter::new(),
        ));

        let update_history_id = uuid::Uuid::now_v7();
        let (_output_tx, output_rx) = tokio::sync::mpsc::channel(1);
        let (_early_tx, early_result_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_channels_tx, channels_rx) =
            tokio::sync::oneshot::channel::<uptrakit_agent_core::update::InteractiveChannels>();
        runtime.in_flight_update = Some(InFlightUpdate {
            update_history_id,
            handle: tokio::spawn(async {
                std::future::pending::<uptrakit_agent_core::update::UpdateExecutionResult>().await
            }),
            output_rx,
            early_result_rx,
            early_sent: false,
            stdin_tx: None,
            signal_tx: None,
            attention_rx: None,
            channels_rx: Some(channels_rx),
        });

        let mut transport = MockTransport::new();
        runtime
            .on_connected(&mut transport)
            .await
            .expect("connect should succeed");

        let replay_msg = transport
            .send_log()
            .iter()
            .find_map(|msg| match msg {
                ServiceMessage::UpdateStarted(payload) => Some(payload),
                _ => None,
            })
            .expect("expected UpdateStarted replay after reconnect");

        assert_eq!(replay_msg.update_history_id, update_history_id);
        assert!(
            replay_msg.interactive,
            "pending channels_rx must report interactive intent"
        );

        if let Some(update) = runtime.in_flight_update.take() {
            update.handle.abort();
        }
    }

    #[cfg(feature = "interactive")]
    #[tokio::test]
    async fn poll_in_flight_update_resolves_interactive_channels_ok() {
        let update_history_id = uuid::Uuid::now_v7();
        let (_output_tx, output_rx) = tokio::sync::mpsc::channel(1);
        let (_early_tx, early_result_rx) = tokio::sync::mpsc::unbounded_channel();
        let (channels_tx, channels_rx) =
            tokio::sync::oneshot::channel::<uptrakit_agent_core::update::InteractiveChannels>();

        let mut in_flight_update = Some(InFlightUpdate {
            update_history_id,
            handle: tokio::spawn(async {
                std::future::pending::<uptrakit_agent_core::update::UpdateExecutionResult>().await
            }),
            output_rx,
            early_result_rx,
            early_sent: false,
            stdin_tx: None,
            signal_tx: None,
            attention_rx: None,
            channels_rx: Some(channels_rx),
        });

        let (test_stdin_tx, mut test_stdin_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(4);
        let (test_signal_tx, _test_signal_rx) = tokio::sync::mpsc::channel::<i32>(4);
        let (_test_attention_tx, test_attention_rx) = tokio::sync::mpsc::channel::<()>(1);
        channels_tx
            .send((test_stdin_tx, test_signal_tx, test_attention_rx))
            .expect("channels receiver still live");

        let event = poll_in_flight_update(&mut in_flight_update).await;
        let UpdateEvent::InteractiveChannelsResolved(Ok((stdin_tx, signal_tx, attention_rx))) =
            event
        else {
            panic!("expected InteractiveChannelsResolved(Ok(..)), got a different event");
        };

        // Apply the event exactly as the run loop does.
        if let Some(update) = in_flight_update.as_mut() {
            update.stdin_tx = Some(stdin_tx);
            update.signal_tx = Some(signal_tx);
            update.attention_rx = Some(attention_rx);
        }

        let update = in_flight_update.as_ref().expect("update still in flight");
        assert!(update.stdin_tx.is_some());
        assert!(update.channels_rx.is_none());

        update
            .stdin_tx
            .as_ref()
            .expect("stdin_tx populated")
            .try_send(vec![b'x'])
            .expect("stdin channel accepts data");
        let received = test_stdin_rx
            .try_recv()
            .expect("test receiver should observe the forwarded stdin bytes");
        assert_eq!(received, vec![b'x']);

        if let Some(update) = in_flight_update.take() {
            update.handle.abort();
        }
    }

    #[cfg(feature = "interactive")]
    #[tokio::test]
    async fn poll_in_flight_update_resolves_interactive_channels_err_and_clears_receiver() {
        let update_history_id = uuid::Uuid::now_v7();
        let (_output_tx, output_rx) = tokio::sync::mpsc::channel(1);
        let (_early_tx, early_result_rx) = tokio::sync::mpsc::unbounded_channel();
        let (channels_tx, channels_rx) =
            tokio::sync::oneshot::channel::<uptrakit_agent_core::update::InteractiveChannels>();

        let mut in_flight_update = Some(InFlightUpdate {
            update_history_id,
            handle: tokio::spawn(async {
                std::future::pending::<uptrakit_agent_core::update::UpdateExecutionResult>().await
            }),
            output_rx,
            early_result_rx,
            early_sent: false,
            stdin_tx: None,
            signal_tx: None,
            attention_rx: None,
            channels_rx: Some(channels_rx),
        });

        // Drop the sender without ever promoting — the receiver resolves to
        // an error, mirroring an update that completes/falls back before the
        // pipeline reaches PTY promotion.
        drop(channels_tx);

        let event = poll_in_flight_update(&mut in_flight_update).await;
        assert!(
            matches!(event, UpdateEvent::InteractiveChannelsResolved(Err(_))),
            "expected InteractiveChannelsResolved(Err(_))"
        );

        let update = in_flight_update.as_ref().expect("update still in flight");
        assert!(
            update.channels_rx.is_none(),
            "resolved receiver must be cleared, not re-polled"
        );
        assert!(update.stdin_tx.is_none());

        if let Some(update) = in_flight_update.take() {
            update.handle.abort();
        }
    }

    #[tokio::test]
    async fn machine_id_mismatch_forwards_service_audit_event() {
        let mut runtime = AgentRuntime::new(runtime_config(
            tempfile::tempdir()
                .expect("tempdir")
                .path()
                .join("update-freeze"),
            RuntimeAuditEmitter::new(),
        ));
        runtime.machine_id = "machine-1".to_string();

        let mut transport = MockTransport::new();
        runtime
            .handle_controller_message(
                ControllerMessage::CheckVersions(CheckVersionsPayload {
                    host_machine_id: "machine-2".to_string(),
                    assignments: Vec::new(),
                }),
                &mut transport,
            )
            .await;

        let events = forwarded_audit_events(&transport);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action_type, "system.service.machine_id.validate");
        assert_eq!(events[0].outcome, "denied");
        let details = serde_json::from_str::<serde_json::Value>(
            events[0]
                .details_json
                .as_deref()
                .expect("machine-id mismatch should include details"),
        )
        .expect("details should be valid json");
        assert_eq!(details["expected_machine_id"], json!("machine-1"));
        assert_eq!(details["received_machine_id"], json!("machine-2"));
        assert_eq!(details["accepted"], json!(false));
    }

    #[tokio::test]
    async fn freeze_apply_forwards_service_audit_event() {
        let temp = tempfile::tempdir().expect("tempdir");
        let freeze_path = temp.path().join("update-freeze");
        let mut runtime = AgentRuntime::new(runtime_config(
            freeze_path.clone(),
            RuntimeAuditEmitter::new(),
        ));
        let mut transport = MockTransport::new();

        runtime
            .handle_controller_message(
                ControllerMessage::SetUpdateFreeze(SetUpdateFreezePayload {
                    enabled: true,
                    reason: Some("test".to_string()),
                }),
                &mut transport,
            )
            .await;
        assert!(tokio::fs::try_exists(&freeze_path).await.expect("exists"));

        let events = forwarded_audit_events(&transport);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action_type, "system.service.update_freeze.apply");
        assert_eq!(events[0].outcome, "success");
        let details = serde_json::from_str::<serde_json::Value>(
            events[0]
                .details_json
                .as_deref()
                .expect("freeze apply should include details"),
        )
        .expect("details should be valid json");
        assert_eq!(details["enabled"], json!(true));
        assert_eq!(details["reason"], json!("test"));
    }

    #[tokio::test]
    async fn freeze_apply_directory_creation_failure_emits_failed_audit_event() {
        let temp = tempfile::tempdir().expect("tempdir");
        let blocking_parent = temp.path().join("blocking-parent");
        tokio::fs::write(&blocking_parent, "not-a-directory")
            .await
            .expect("blocking parent file");
        let freeze_path = blocking_parent.join("update-freeze");
        let forwarder = Arc::new(RecordingForwarder::default());

        handle_set_update_freeze(
            &freeze_path,
            SetUpdateFreezePayload {
                enabled: true,
                reason: Some("test".to_string()),
            },
            &RuntimeAuditEmitter::with_forwarder(forwarder.clone()),
        )
        .await;

        let events = forwarder.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action, "system.service.update_freeze.apply");
        assert_eq!(events[0].level, tracing::Level::ERROR);
        let details = events[0]
            .details
            .as_str()
            .expect("failure details should be a string");
        assert!(details.contains("enabled=true"));
        assert!(details.contains("reason=test"));
        assert!(details.contains("operation=create_directory"));
    }

    #[tokio::test]
    async fn freeze_remove_failure_emits_failed_audit_event() {
        let temp = tempfile::tempdir().expect("tempdir");
        let freeze_path = temp.path().join("update-freeze");
        tokio::fs::create_dir(&freeze_path)
            .await
            .expect("freeze path directory");
        let forwarder = Arc::new(RecordingForwarder::default());

        handle_set_update_freeze(
            &freeze_path,
            SetUpdateFreezePayload {
                enabled: false,
                reason: Some("test".to_string()),
            },
            &RuntimeAuditEmitter::with_forwarder(forwarder.clone()),
        )
        .await;

        let events = forwarder.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].action, "system.service.update_freeze.apply");
        assert_eq!(events[0].level, tracing::Level::ERROR);
        let details = events[0]
            .details
            .as_str()
            .expect("failure details should be a string");
        assert!(details.contains("enabled=false"));
        assert!(details.contains("reason=test"));
        assert!(details.contains("operation=remove_file"));
    }

    #[tokio::test]
    async fn freeze_remove_not_found_remains_noop_for_audit() {
        let temp = tempfile::tempdir().expect("tempdir");
        let freeze_path = temp.path().join("update-freeze");
        let forwarder = Arc::new(RecordingForwarder::default());

        handle_set_update_freeze(
            &freeze_path,
            SetUpdateFreezePayload {
                enabled: false,
                reason: Some("test".to_string()),
            },
            &RuntimeAuditEmitter::with_forwarder(forwarder.clone()),
        )
        .await;

        assert!(forwarder.events().is_empty());
    }

    #[tokio::test]
    async fn audit_forwarding_does_not_drop_when_many_events_are_buffered() {
        let mut runtime = AgentRuntime::new(runtime_config(
            tempfile::tempdir()
                .expect("tempdir")
                .path()
                .join("update-freeze"),
            RuntimeAuditEmitter::new(),
        ));
        let mut transport = MockTransport::new();

        let event_count = 256;
        for _ in 0..event_count {
            runtime
                .audit_emitter
                .update_gate("ExecuteUpdate", "cooldown", None, None, None, None);
        }

        runtime.drain_audit_events(&mut transport).await;

        assert_eq!(forwarded_audit_events(&transport).len(), event_count);
    }

    #[tokio::test]
    async fn injected_audit_emitter_is_preserved_when_runtime_forwarding_is_added() {
        let forwarder = Arc::new(RecordingForwarder::default());
        let mut runtime = AgentRuntime::new(runtime_config(
            tempfile::tempdir()
                .expect("tempdir")
                .path()
                .join("update-freeze"),
            RuntimeAuditEmitter::with_forwarder(forwarder.clone()),
        ));
        runtime.machine_id = "machine-1".to_string();

        let mut transport = MockTransport::new();
        runtime
            .handle_controller_message(
                ControllerMessage::CheckVersions(CheckVersionsPayload {
                    host_machine_id: "machine-2".to_string(),
                    assignments: Vec::new(),
                }),
                &mut transport,
            )
            .await;

        assert_eq!(forwarder.events().len(), 1);
        assert_eq!(forwarded_audit_events(&transport).len(), 1);
    }
}
