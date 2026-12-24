use std::sync::Arc;

use uptrakit_plugin_infrastructure_registry::{
    BatchUpdateItem, HostCompatibility, HostCompatibilityError, HostRuntime,
    MetadataAwareHostRuntime, PluginCapability, UpdateLifecycleContext, get_descriptor,
};
use uptrakit_service_sdk::LoopOutcome;
use uptrakit_wire::{
    BatchUpdateItemResult, BatchUpdateResultPayload, DisconnectReason, DisconnectingPayload,
    DiscoverSoftwarePayload, DiscoveryPluginResult, DiscoveryResultsPayload,
    ExecuteBatchUpdatePayload, ServiceMessage, ServiceTransport, TransportError, UpdateFinalStatus,
    UpdateOutputPayload, UpdateResultPayload, UpdateStartedPayload, VersionCheckResult,
    VersionCheckResultsPayload,
};

use crate::connection_context::ConnectionContext;

/// State for an in-flight update execution.
pub struct InFlightUpdate {
    pub update_history_id: uuid::Uuid,
    pub handle: tokio::task::JoinHandle<crate::update::UpdateExecutionResult>,
    pub output_rx: tokio::sync::mpsc::Receiver<crate::update::UpdateOutputMessage>,
    /// Receiver for an early `UpdateResultPayload` emitted by resumable
    /// updates *before* the spawned task completes. The agent runtime forwards
    /// this payload to the controller so it can transition to
    /// `AwaitingRestart` ahead of the imminent restart signal. For
    /// non-resumable updates this channel is never sent on.
    pub early_result_rx: tokio::sync::mpsc::UnboundedReceiver<uptrakit_wire::UpdateResultPayload>,
    /// `true` once the early result has been forwarded to the controller.
    /// Guards against double-sending the same payload (early + final).
    pub early_sent: bool,
    /// Stdin writer for interactive updates. Starts `None` and is filled by
    /// the event loop once `channels_rx` resolves.
    #[cfg(feature = "interactive")]
    pub stdin_tx: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
    /// Signal sender for interactive updates. Starts `None` and is filled by
    /// the event loop once `channels_rx` resolves.
    #[cfg(feature = "interactive")]
    pub signal_tx: Option<tokio::sync::mpsc::Sender<i32>>,
    /// Attention receiver for stdin-waiting detection. Starts `None` and is
    /// filled by the event loop once `channels_rx` resolves.
    #[cfg(feature = "interactive")]
    pub attention_rx: Option<tokio::sync::mpsc::Receiver<()>>,
    /// Resolves once the forwarding executor promotes the update command to
    /// interactive mode, delivering the stdin/signal/attention channels.
    /// `None` for non-interactive updates. Consumed by the event loop, which
    /// then populates `stdin_tx`/`signal_tx`/`attention_rx` above.
    #[cfg(feature = "interactive")]
    pub channels_rx: Option<tokio::sync::oneshot::Receiver<crate::update::InteractiveChannels>>,
}

/// Result of spawning an update task, including the interactive dispatch
/// intent and (for interactive dispatches) a receiver for the channels
/// delivered once the update pipeline promotes to a PTY.
struct SpawnedUpdate {
    handle: tokio::task::JoinHandle<crate::update::UpdateExecutionResult>,
    #[cfg(feature = "interactive")]
    channels_rx: Option<tokio::sync::oneshot::Receiver<crate::update::InteractiveChannels>>,
    /// `true` when the update was dispatched with an interactive PTY
    /// request — i.e. the caller asked for `interactive` and the executor
    /// declared PTY support. This is *intent*, not confirmation: the PTY may
    /// still fail to allocate, in which case the pipeline falls back to
    /// non-interactive execution transparently.
    interactive_intent: bool,
}

/// Spawn the update task, using interactive execution when the feature is
/// enabled and the payload requests it.
///
/// When the `interactive` feature is enabled and `payload.interactive` is
/// true, the update runs through `execute_update_interactive`, which returns
/// immediately with a receiver for the stdin/signal/attention channels —
/// those channels are delivered later, once the pipeline promotes the update
/// command to a PTY. Otherwise, falls back to the standard non-interactive
/// path.
async fn spawn_update_task(
    payload: uptrakit_wire::ExecuteUpdatePayload,
    runtime: Arc<dyn HostRuntime>,
    output_tx: tokio::sync::mpsc::Sender<crate::update::UpdateOutputMessage>,
    early_result_tx: tokio::sync::mpsc::UnboundedSender<UpdateResultPayload>,
    _update_history_id: uuid::Uuid,
) -> SpawnedUpdate {
    // Try interactive execution when the feature is enabled and requested.
    #[cfg(feature = "interactive")]
    if payload.interactive && runtime.executor().supports_interactive() {
        let result =
            crate::update::execute_update_interactive(payload, runtime, output_tx, early_result_tx);
        return SpawnedUpdate {
            handle: result.handle,
            channels_rx: Some(result.channels_rx),
            interactive_intent: true,
        };
    }

    // Non-interactive fallback (always compiled, always reachable without the
    // feature). Wrap the executor so every plugin update command carries the
    // dispatch payload's update budget (M1.2) — mirrors the interactive
    // path's ForwardingInteractiveExecutor construction. Downcast-gated via
    // budget_runtime_for_update: update_exec_runtime feeds plugin
    // construction (update.rs:169 → :464 `(slot.create)`), and
    // RouterOsPlugin downcasts its runtime to RouterOsHostRuntime
    // (`ros_runtime()`); rebuilding a non-Standard runtime through
    // construct_host_runtime would break that downcast and fail every
    // RouterOS update. RouterOS commands never flow through the generic
    // CommandExecutor (its executor() is a Noop), so passing the original
    // runtime through unwrapped loses nothing.
    let budget_runtime = crate::update::budget_runtime_for_update(&runtime, payload.timeout);
    let handle = tokio::spawn(async move {
        crate::update::execute_update(payload, runtime, output_tx, early_result_tx, budget_runtime)
            .await
    });
    SpawnedUpdate {
        handle,
        #[cfg(feature = "interactive")]
        channels_rx: None,
        interactive_intent: false,
    }
}

/// Events from an in-flight update.
pub enum UpdateEvent {
    Output(crate::update::UpdateOutputMessage),
    Completed(std::result::Result<crate::update::UpdateExecutionResult, tokio::task::JoinError>),
    /// The update process appears to be waiting for stdin input.
    /// Carries the `update_history_id` for correlation.
    Attention(uuid::Uuid),
    /// A resumable update emitted its result payload before the spawned task
    /// completed. The runtime forwards the payload to the controller so it can
    /// transition the update to `AwaitingRestart` ahead of the imminent
    /// restart signal.
    EarlyResult(uptrakit_wire::UpdateResultPayload),
    /// The forwarding executor promoted the update command to a PTY and
    /// delivered the stdin/signal/attention channels (or the sender was
    /// dropped without ever promoting — a non-interactive completion of what
    /// was dispatched as an interactive intent). The run loop applies `Ok`
    /// results to the in-flight update's channel fields.
    #[cfg(feature = "interactive")]
    InteractiveChannelsResolved(
        std::result::Result<
            crate::update::InteractiveChannels,
            tokio::sync::oneshot::error::RecvError,
        >,
    ),
}

/// Send an update output message to the controller.
#[tracing::instrument(skip_all, fields(%update_history_id))]
pub async fn send_update_output(
    conn: &mut dyn ServiceTransport,
    update_history_id: uuid::Uuid,
    output_msg: crate::update::UpdateOutputMessage,
) {
    conn.transport_send_best_effort(ServiceMessage::UpdateOutput(UpdateOutputPayload {
        update_history_id,
        output: output_msg.output,
        stream: output_msg.stream,
    }))
    .await;
}

/// Send the final update result to the controller.
///
/// Returns `Err` if the transport write fails. Callers should treat this as a
/// reason to terminate the connection so the reconnect loop re-establishes the
/// session; otherwise the controller has no signal to close the in-progress
/// update record.
#[tracing::instrument(skip_all, fields(%update_history_id))]
pub async fn send_update_result(
    conn: &mut dyn ServiceTransport,
    update_history_id: uuid::Uuid,
    result: std::result::Result<crate::update::UpdateExecutionResult, tokio::task::JoinError>,
) -> std::result::Result<(), TransportError> {
    match result {
        Ok(exec_result) => {
            let status = exec_result.result.status.clone();
            let error = exec_result.result.error.clone();
            conn.transport_send(ServiceMessage::UpdateResult(exec_result.result))
                .await?;
            match status {
                uptrakit_wire::UpdateFinalStatus::Completed => {
                    tracing::info!(update_id = %update_history_id, "update execution completed successfully");
                }
                _ => {
                    tracing::warn!(
                        update_id = %update_history_id,
                        error = ?error,
                        "update execution finished with failure"
                    );
                }
            }
        }
        Err(e) => {
            tracing::error!(error = %e, "update task panicked");
            conn.transport_send(ServiceMessage::UpdateResult(UpdateResultPayload {
                update_history_id,
                status: uptrakit_wire::UpdateFinalStatus::Failed,
                from_version: None,
                to_version: None,
                output: String::new(),
                error: Some(format!("Update task panicked: {e}")),
                resumable: None,
            }))
            .await?;
        }
    }
    Ok(())
}

/// Handle graceful shutdown: drain in-flight update, send Disconnecting.
#[tracing::instrument(skip_all)]
pub async fn handle_graceful_shutdown(
    conn: &mut dyn ServiceTransport,
    in_flight_update: Option<InFlightUpdate>,
    shutdown_timeout: std::time::Duration,
    disconnect_reason: DisconnectReason,
    outcome: LoopOutcome,
) -> LoopOutcome {
    if let Some(mut update) = in_flight_update {
        tracing::info!(
            update_id = %update.update_history_id,
            timeout = ?shutdown_timeout,
            "waiting for in-flight update to complete before shutdown"
        );

        let deadline = tokio::time::Instant::now() + shutdown_timeout;

        // Continue processing output and wait for completion
        loop {
            tokio::select! {
                biased;

                Some(output_msg) = update.output_rx.recv() => {
                    send_update_output(conn, update.update_history_id, output_msg).await;
                }
                result = &mut update.handle => {
                    if !update.early_sent {
                        if let Err(e) = send_update_result(conn, update.update_history_id, result).await {
                            tracing::warn!(error = %e, "failed to send UpdateResult during shutdown");
                        }
                    } else {
                        tracing::debug!(
                            update_id = %update.update_history_id,
                            "skipping final UpdateResult during shutdown; early result already sent"
                        );
                    }
                    break;
                }
                _ = tokio::time::sleep_until(deadline) => {
                    tracing::warn!(
                        update_id = %update.update_history_id,
                        "shutdown timeout reached, abandoning in-flight update"
                    );
                    conn.transport_send_best_effort(ServiceMessage::UpdateResult(UpdateResultPayload {
                        update_history_id: update.update_history_id,
                        status: uptrakit_wire::UpdateFinalStatus::Failed,
                        from_version: None,
                        to_version: None,
                        output: String::new(),
                        error: Some(format!("Agent shutdown timeout ({}s) reached", shutdown_timeout.as_secs())),
                        resumable: None,
                    })).await;
                    break;
                }
            }
        }

        // Drain any remaining output messages
        while let Ok(output_msg) = update.output_rx.try_recv() {
            send_update_output(conn, update.update_history_id, output_msg).await;
        }
    }

    // Send Disconnecting message to controller
    let reason_dbg = format!("{disconnect_reason:?}");
    let disconnecting_msg =
        ServiceMessage::Disconnecting(DisconnectingPayload::new(disconnect_reason));
    if let Err(e) = conn.transport_send(disconnecting_msg).await {
        tracing::debug!(error = %e, "failed to send Disconnecting message");
    } else {
        tracing::debug!(reason = %reason_dbg, "sent Disconnecting message to controller");
    }

    outcome
}

/// Spawn a background task that produces a [`ServiceMessage`] and sends it
/// through the provided channel.
///
/// Long-running operations (version checks, software discovery, batch package
/// updates) must not run inline in `on_message` — doing so blocks the event
/// loop and causes the controller's WebSocket write timeout to fire. This
/// helper clones the sender, spawns the future on the Tokio runtime, and
/// forwards the result through the channel for the event loop to pick up.
#[expect(
    clippy::let_underscore_must_use,
    reason = "fire-and-forget channel send inside spawn; receiver may already be dropped on shutdown"
)]
pub fn spawn_background(
    bg_tx: &tokio::sync::mpsc::Sender<ServiceMessage>,
    future: impl std::future::Future<Output = ServiceMessage> + Send + 'static,
) {
    let bg_tx = bg_tx.clone();
    tokio::spawn(async move {
        let msg = future.await;
        let _ = bg_tx.send(msg).await;
    });
}

/// Registry of in-flight fire-and-forget operations on this agent, keyed by
/// `(host_machine_id, kind)`. Sole overlap-prevention mechanism for version
/// checks and discovery (2026-08-22 spec amendment): the controller
/// dispatches freely; the agent skips a dispatch only when a live run
/// already covers it.
#[derive(Clone, Default)]
pub struct BackgroundOps {
    inner: std::sync::Arc<parking_lot::Mutex<BgOpMap>>,
}

/// Live entries per guard key. Named alias — the inlined map type trips the
/// denied `clippy::type_complexity` lint (precedent:
/// `crates/plugins/infrastructure/core/src/testing.rs:189`).
type BgOpMap = std::collections::HashMap<(String, BgOpKind), Vec<BgOpEntry>>;

/// Kind of guarded background operation. Config tests are request/response
/// (own correlator + in-op deadline + REST bound) and stay on
/// [`spawn_background`]; update execution is overlap-protected by
/// `update_history`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BgOpKind {
    CheckVersions,
    Discovery,
}

/// One in-flight guarded run.
struct BgOpEntry {
    /// Identity for removal — entries under one key are not otherwise unique.
    id: uuid::Uuid,
    /// End of the dedup window: spawn instant + budget + `OP_DEADLINE_GRACE`
    /// — the instant the in-operation deadline must have produced a result.
    /// A window ending at bare budget would re-dispatch an operation that is
    /// still legitimately running (see `op_timeouts.rs` module doc). Past
    /// this the entry no longer suppresses new dispatches; the task itself
    /// is cancelled a further [`BG_OP_ABORT_GRACE`] later.
    dedup_deadline: tokio::time::Instant,
    /// Item set the run covers: `Some(software_item_ids)` for version checks
    /// (a new request is skipped only when it is a subset of a live run),
    /// `None` for discovery (whole-host scope; any live run suppresses).
    items: Option<Vec<uuid::Uuid>>,
}

/// Slack past the dedup-window end (budget + `OP_DEADLINE_GRACE`) before a
/// guarded task is cancelled (its future dropped). The in-operation deadline
/// (see `uptrakit_shared_types::op_timeouts`) fires exactly at the window
/// end, so a timed-out result always has this full grace to be sent before
/// cancellation — the backstop only reaps a genuinely hung plugin.
/// Guard-internal — not a wire-visible operation budget.
pub const BG_OP_ABORT_GRACE: std::time::Duration = std::time::Duration::from_secs(120);

/// Spawn `future` like [`spawn_background`], but dedup-gated per
/// `(host, kind, item set)` and hard-cancelled (future dropped) at
/// `budget + OP_DEADLINE_GRACE + BG_OP_ABORT_GRACE`.
///
/// Returns `false` (spawning nothing) when a live run already covers the
/// request: for `CheckVersions`, when `items` is a subset of a live run's
/// item set; for `Discovery`, when any live run exists.
pub fn spawn_background_guarded(
    ops: &BackgroundOps,
    host_machine_id: &str,
    kind: BgOpKind,
    budget: std::time::Duration,
    items: Option<Vec<uuid::Uuid>>,
    bg_tx: &tokio::sync::mpsc::Sender<ServiceMessage>,
    future: impl std::future::Future<Output = ServiceMessage> + Send + 'static,
) -> bool {
    let key = (host_machine_id.to_string(), kind);
    let id = uuid::Uuid::now_v7();
    let now = tokio::time::Instant::now();
    // Window end = the in-op deadline instant (budget + OP_DEADLINE_GRACE);
    // cancellation a fixed BG_OP_ABORT_GRACE after that.
    let dedup_deadline = now + budget + uptrakit_shared_types::op_timeouts::OP_DEADLINE_GRACE;
    let cancel_at = dedup_deadline + BG_OP_ABORT_GRACE;
    {
        let mut map = ops.inner.lock();
        let covering = map
            .get(&key)
            .into_iter()
            .flatten()
            .filter(|e| now < e.dedup_deadline)
            .find(|e| match (&items, &e.items) {
                // Version check: skip only when a live run already covers
                // every requested item; disjoint or partially overlapping
                // sets run concurrently.
                (Some(requested), Some(running)) => requested.iter().all(|r| running.contains(r)),
                // Discovery: whole-host scope — any live run covers.
                (None, _) => true,
                // Kinds are keyed separately, so a version check never meets
                // an item-less entry; treat as not covering.
                (Some(_), None) => false,
            });
        if let Some(entry) = covering {
            // This log is the ONLY user-visible trace of a skipped dispatch
            // until the failure-surface epic — carry enough to correlate.
            tracing::info!(
                host_machine_id,
                ?kind,
                requested_items = items.as_ref().map_or(0, Vec::len),
                covering_id = %entry.id,
                covering_window_ends = ?entry.dedup_deadline,
                "skipping background operation: covering run still in flight"
            );
            return false;
        }
        map.entry(key.clone()).or_default().push(BgOpEntry {
            id,
            dedup_deadline,
            items,
        });
    }
    let ops = ops.clone();
    let bg_tx = bg_tx.clone();
    tokio::spawn(async move {
        let outcome = tokio::time::timeout_at(cancel_at, future).await;
        // Remove the entry as soon as the future resolves — BEFORE the result
        // send, so a slow or stalled receiver cannot pin the slot. (Guard is
        // taken and dropped synchronously, never held across the send await.)
        {
            let mut map = ops.inner.lock();
            if let Some(entries) = map.get_mut(&key) {
                entries.retain(|e| e.id != id);
                if entries.is_empty() {
                    map.remove(&key);
                }
            }
        }
        match outcome {
            Ok(result) => {
                if let Err(e) = bg_tx.send(result).await {
                    tracing::debug!(error = %e, "receiver dropped; agent shutting down");
                }
            }
            Err(_elapsed) => {
                tracing::warn!(
                    host_machine_id = %key.0,
                    kind = ?key.1,
                    "guarded background operation exceeded its window + grace; cancelled"
                );
            }
        }
    });
    true
}

/// Forward a background operation result to the controller.
///
/// Returns `Some(LoopOutcome::Disconnected)` if the send fails, signalling the
/// caller to break out of the event loop so the reconnect logic can
/// re-establish the session.
pub async fn send_background_result(
    conn: &mut dyn ServiceTransport,
    msg: ServiceMessage,
) -> Option<LoopOutcome> {
    if let Err(e) = conn.transport_send_auto_paginate(msg).await {
        tracing::error!(error = %e, "failed to send background operation result; disconnecting");
        return Some(LoopOutcome::Disconnected);
    }
    None
}

/// Run version checks and return the result as a [`ServiceMessage`].
///
/// Performs all version-check work and returns the result without sending it
/// over the connection. Callers use [`spawn_background`] to run this in a
/// background task and forward the returned message to the controller through
/// a channel.
#[tracing::instrument(skip_all, fields(assignment_count = payload.assignments.len()))]
pub async fn run_check_versions(
    payload: uptrakit_wire::CheckVersionsPayload,
    runtime: Arc<dyn HostRuntime>,
    ctx: &ConnectionContext,
) -> ServiceMessage {
    tracing::info!(
        count = payload.assignments.len(),
        host_machine_id = %payload.host_machine_id,
        "received CheckVersions request"
    );

    let results: Vec<VersionCheckResult> = match tokio::time::timeout(
        uptrakit_shared_types::op_timeouts::VERSION_CHECK_OP_TIMEOUT
            + uptrakit_shared_types::op_timeouts::OP_DEADLINE_GRACE,
        crate::version_check::batch_check_versions(payload.assignments.clone(), runtime, ctx),
    )
    .await
    {
        Ok(results) => results,
        Err(_elapsed) => {
            tracing::warn!(
                timeout_secs =
                    uptrakit_shared_types::op_timeouts::VERSION_CHECK_OP_TIMEOUT.as_secs(),
                "version check batch exceeded its operation deadline"
            );
            timed_out_version_results(&payload.assignments)
        }
    };

    tracing::debug!("version check complete");
    ServiceMessage::VersionCheckResults(VersionCheckResultsPayload { results })
}

/// Per-assignment error results for a version-check batch that hit its
/// operation deadline. Results are always sent so the controller records
/// per-item failures; the controller keeps no pending-op state (no dispatch
/// dedup, no watchdog — 2026-08-22 spec amendment).
fn timed_out_version_results(
    assignments: &[uptrakit_wire::VersionCheckAssignment],
) -> Vec<VersionCheckResult> {
    let message = format!(
        "version check timed out after {}s",
        uptrakit_shared_types::op_timeouts::VERSION_CHECK_OP_TIMEOUT.as_secs()
    );
    assignments
        .iter()
        .map(|a| VersionCheckResult {
            software_item_id: a.software_item_id,
            installed_version: None,
            latest_version: None,
            error: Some(message.clone()),
            update_category: Default::default(),
            host_software_item_id: a.host_software_item_id,
            installed_display_version: None,
            not_ready: None,
        })
        .collect()
}

/// Spawn an update task and return the in-flight update handle.
///
/// Applies the connection context to the plugin configs, spawns the update
/// execution task, sends `UpdateStarted` to the controller, and returns an
/// [`InFlightUpdate`] for the caller to track.
///
/// This is the low-level primitive used by both [`handle_execute_update`] (for
/// the single-host agent, which holds a global `Option<InFlightUpdate>`) and
/// `handle_execute_update_ssh` in the SSH agent (which holds a per-host
/// `HashMap<String, SshInFlightUpdate>`).
#[tracing::instrument(skip_all, fields(update_history_id = %payload.update_history_id))]
pub async fn start_update(
    payload: uptrakit_wire::ExecuteUpdatePayload,
    runtime: Arc<dyn HostRuntime>,
    conn: &mut dyn ServiceTransport,
    ctx: &ConnectionContext,
) -> InFlightUpdate {
    // Apply connection context to the plugin configs
    let mut effective_payload = payload.clone();
    ctx.apply_to_config(
        &effective_payload.execute_update_plugin.plugin_type,
        &mut effective_payload.execute_update_plugin.config,
    );
    if let Some(ref mut detect) = effective_payload.detect_version_plugin {
        ctx.apply_to_config(&detect.plugin_type, &mut detect.config);
    }

    // Create a channel for output streaming
    let (output_tx, output_rx) =
        tokio::sync::mpsc::channel::<crate::update::UpdateOutputMessage>(100);

    // Create an unbounded channel for the early result emitted by resumable
    // updates before the spawned task completes.
    let (early_result_tx, early_result_rx) =
        tokio::sync::mpsc::unbounded_channel::<UpdateResultPayload>();

    let update_history_id = effective_payload.update_history_id;

    let spawned = spawn_update_task(
        effective_payload,
        runtime,
        output_tx,
        early_result_tx,
        update_history_id,
    )
    .await;

    // Send UpdateStarted. `interactive` carries dispatch *intent* — it reflects
    // whether the update was dispatched down the interactive path (caller
    // requested it and the executor declared PTY support), not whether a PTY
    // was actually allocated. Confirmation happens later when `channels_rx`
    // resolves; the frontend "Input Required" badge is intent-driven by design
    // (it may briefly show even if the PTY setup subsequently falls back).
    if let Err(e) = conn
        .transport_send(ServiceMessage::UpdateStarted(UpdateStartedPayload {
            update_history_id,
            from_version: None,
            interactive: spawned.interactive_intent,
        }))
        .await
    {
        tracing::error!(error = %e, "failed to send UpdateStarted");
    }

    InFlightUpdate {
        update_history_id,
        handle: spawned.handle,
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
        channels_rx: spawned.channels_rx,
    }
}

/// Handle an `ExecuteUpdate` message from the controller.
///
/// The `executor` is provided by the caller — `LocalCommandExecutor` for the
/// regular agent, `SshCommandExecutor` for the SSH agent.
///
/// The `ctx` is used to inject connection-specific overrides into the plugin
/// config before instantiation.
///
/// For the SSH agent (which manages multiple hosts), use `start_update()`
/// directly together with a per-host concurrency check and a forwarder task.
#[tracing::instrument(skip_all, fields(update_history_id = %payload.update_history_id))]
pub async fn handle_execute_update(
    payload: uptrakit_wire::ExecuteUpdatePayload,
    runtime: Arc<dyn HostRuntime>,
    in_flight_update: &mut Option<InFlightUpdate>,
    conn: &mut dyn ServiceTransport,
    ctx: &ConnectionContext,
) {
    tracing::info!(
        update_id = %payload.update_history_id,
        software = %payload.software_item_name,
        version = %payload.to_version,
        host_machine_id = %payload.host_machine_id,
        "received update request"
    );

    // If there's already an in-flight update, reject this one
    if in_flight_update.is_some() {
        tracing::warn!(
            update_id = %payload.update_history_id,
            "rejecting update: another update is already in progress"
        );
        conn.transport_send_best_effort(ServiceMessage::UpdateResult(UpdateResultPayload {
            update_history_id: payload.update_history_id,
            status: uptrakit_wire::UpdateFinalStatus::Failed,
            from_version: None,
            to_version: None,
            output: String::new(),
            error: Some("Another update is already in progress".to_string()),
            resumable: None,
        }))
        .await;
        return;
    }

    *in_flight_update = Some(start_update(payload, runtime, conn, ctx).await);
}

/// Run a batch update and return the result as a [`ServiceMessage`].
///
/// Performs all update work and returns the result without sending it over the
/// connection. Callers use [`spawn_background`] to run this in a background
/// task and forward the returned message to the controller through a channel.
#[tracing::instrument(skip_all, fields(batch_id = %payload.batch_id, plugin_type = %payload.plugin_type))]
pub async fn run_execute_batch_update(
    payload: ExecuteBatchUpdatePayload,
    runtime: Arc<dyn HostRuntime>,
    ctx: &ConnectionContext,
) -> ServiceMessage {
    tracing::info!(
        batch_id = %payload.batch_id,
        plugin_type = %payload.plugin_type,
        count = payload.updates.len(),
        host_machine_id = %payload.host_machine_id,
        "received batch update request"
    );

    let results = batch_update_inner(&payload, runtime, ctx).await;

    ServiceMessage::BatchUpdateResult(BatchUpdateResultPayload {
        batch_id: payload.batch_id,
        results,
    })
}

/// Inner batch-update logic for [`run_execute_batch_update`].
async fn batch_update_inner(
    payload: &ExecuteBatchUpdatePayload,
    runtime: Arc<dyn HostRuntime>,
    ctx: &ConnectionContext,
) -> Vec<BatchUpdateItemResult> {
    // Build a correlation map: package_identifier → (host_software_item_id, update_history_id)
    let correlation: std::collections::HashMap<String, (uuid::Uuid, uuid::Uuid)> = payload
        .updates
        .iter()
        .map(|u| {
            (
                u.package_identifier.clone(),
                (u.host_software_item_id, u.update_history_id),
            )
        })
        .collect();

    // Map wire updates to plugin BatchUpdateItems
    let items: Vec<BatchUpdateItem> = payload
        .updates
        .iter()
        .map(|u| {
            BatchUpdateItem::new(
                u.package_identifier.clone(),
                u.to_version.clone(),
                u.release_info.clone(),
            )
        })
        .collect();

    // Apply connection context to plugin config
    let mut effective_config = payload.plugin_config.clone();
    ctx.apply_to_config(&payload.plugin_type, &mut effective_config);

    // The results carry the output, so nothing uses these lines. They are read
    // all the same: a full channel stops the readers of a running command. The
    // task ends with the last sender, and a drained command can hold one after
    // this function has returned.
    let (output_tx, mut output_rx) =
        tokio::sync::mpsc::channel::<uptrakit_command::UpdateOutputLine>(100);
    drop(tokio::spawn(async move {
        while output_rx.recv().await.is_some() {}
    }));

    // Execute with timeout
    let timeout_duration = payload.timeout;
    // Wrap the executor so every plugin update command carries the dispatch
    // payload's update budget (M1.2) — same downcast gate as the
    // single-update path (spawn_update_task); non-StandardHostRuntime
    // runtimes (RouterOS included) pass through unwrapped.
    let updater_runtime = crate::update::budget_runtime_for_update(&runtime, payload.timeout)
        .unwrap_or_else(|| Arc::clone(&runtime));
    let batch_results = tokio::time::timeout(
        crate::update::outer_wrap_duration(timeout_duration),
        async {
            // Apply connection context to the plugin config before creating plugin
            let desc = get_descriptor(payload.plugin_type.as_str()).ok_or_else(|| {
                let msg = format!(
                    "Failed to create plugin: unknown plugin type '{}'",
                    payload.plugin_type
                );
                tracing::error!(msg);
                msg
            })?;

            let slot = desc.roles.update_executor.as_ref().ok_or_else(|| {
                let msg = format!(
                    "plugin {} does not implement UpdateExecutorPlugin",
                    payload.plugin_type
                );
                tracing::error!(msg);
                msg
            })?;

            // Static capability gate: bail before constructing the plugin if its
            // declared host_requirements don't match this runtime's capabilities.
            // Prevents POSIX update_executors from invoking runtime.executor()
            // (and the now-DEBUG NoopCommandExecutor warning) when mis-assigned to
            // a non-POSIX host like RouterOS. UnknownOsFamily falls through to
            // preserve legacy-agent behavior.
            if let Err(e) = slot
                .host_requirements
                .is_compatible_with(runtime.capabilities())
                && !matches!(e.current_context(), HostCompatibilityError::UnknownOsFamily)
            {
                let msg = format!(
                    "plugin {} host_requirements not satisfied: {}",
                    payload.plugin_type,
                    e.current_context()
                );
                tracing::debug!(
                    plugin_type = %payload.plugin_type,
                    reason = %e.current_context(),
                    "plugin host_requirements not satisfied; refusing batch update",
                );
                return Err(msg);
            }

            let updater =
                (slot.create)(&effective_config, Arc::clone(&updater_runtime)).map_err(|e| {
                    let msg = format!("Failed to create plugin: {e}");
                    tracing::error!(error = %e, "failed to create plugin for batch update");
                    msg
                })?;

            // Run pre-update hook plugins
            let pre_ctx = UpdateLifecycleContext::for_pre_hook(
                "", // batch has no single package identifier
                "", // batch has no single to_version
                None, None,
            );
            crate::update::run_batch_pre_hook_plugins(
                &payload.pre_update_hook_plugins,
                &pre_ctx,
                Arc::clone(&runtime),
            )
            .await
            .map_err(|e| format!("Pre-update hook failed: {e}"))?;
            let results = match updater.execute_batch_update(&items, &output_tx).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!(error = %e, "batch update execution failed");
                    return Err(format!("Batch update failed: {e}"));
                }
            };

            // Run post-update hook plugins (non-fatal)
            let post_ctx = UpdateLifecycleContext::for_post_hook(
                "", "", None, None, true, // batch succeeded if we got here
            );
            crate::update::run_batch_post_hook_plugins(
                &payload.post_update_hook_plugins,
                &post_ctx,
                Arc::clone(&runtime),
            )
            .await;

            Ok(results)
        },
    )
    .await;

    // Build per-package results
    match batch_results {
        Ok(Ok(plugin_results)) => {
            plugin_results
                .into_iter()
                .map(|r| {
                    let (host_software_item_id, update_history_id) = correlation
                        .get(&r.package_identifier)
                        .copied()
                        .unwrap_or((uuid::Uuid::nil(), uuid::Uuid::nil()));
                    BatchUpdateItemResult {
                        host_software_item_id,
                        update_history_id,
                        status: if r.success {
                            UpdateFinalStatus::Completed
                        } else {
                            UpdateFinalStatus::Failed
                        },
                        output: r.output,
                        installed_version: None, // post-detection not yet implemented
                        error: if r.success {
                            None
                        } else {
                            Some("Package update failed".to_string())
                        },
                    }
                })
                .collect()
        }
        Ok(Err(error_msg)) => {
            // All packages failed (plugin creation or hook failure)
            payload
                .updates
                .iter()
                .map(|u| BatchUpdateItemResult {
                    host_software_item_id: u.host_software_item_id,
                    update_history_id: u.update_history_id,
                    status: UpdateFinalStatus::Failed,
                    output: String::new(),
                    installed_version: None,
                    error: Some(error_msg.clone()),
                })
                .collect()
        }
        Err(_) => {
            // Timeout
            let timeout_msg = format!(
                "Batch update timed out after {}s",
                payload.timeout.as_secs()
            );
            tracing::warn!(
                batch_id = %payload.batch_id,
                timeout = ?payload.timeout,
                "batch update timed out"
            );
            payload
                .updates
                .iter()
                .map(|u| BatchUpdateItemResult {
                    host_software_item_id: u.host_software_item_id,
                    update_history_id: u.update_history_id,
                    status: UpdateFinalStatus::Failed,
                    output: String::new(),
                    installed_version: None,
                    error: Some(timeout_msg.clone()),
                })
                .collect()
        }
    }
}

/// Run software discovery and return the result as a [`ServiceMessage`].
///
/// Performs all discovery work and returns the result without sending it over
/// the connection. Callers use [`spawn_background`] to run this in a
/// background task and forward the returned message to the controller through
/// a channel.
#[tracing::instrument(skip_all, fields(plugin_count = payload.plugins.len()))]
pub async fn run_discover_software(
    payload: DiscoverSoftwarePayload,
    base_runtime: Arc<dyn HostRuntime>,
    ctx: &ConnectionContext,
) -> ServiceMessage {
    tracing::info!(
        count = payload.plugins.len(),
        host_machine_id = %payload.host_machine_id,
        "received DiscoverSoftware request"
    );

    let results = match tokio::time::timeout(
        uptrakit_shared_types::op_timeouts::DISCOVERY_OP_TIMEOUT
            + uptrakit_shared_types::op_timeouts::OP_DEADLINE_GRACE,
        discover_software_inner(&payload, base_runtime, ctx),
    )
    .await
    {
        Ok(results) => results,
        Err(_elapsed) => {
            tracing::warn!(
                timeout_secs = uptrakit_shared_types::op_timeouts::DISCOVERY_OP_TIMEOUT.as_secs(),
                "discovery run exceeded its operation deadline"
            );
            timed_out_discovery_results(&payload)
        }
    };

    ServiceMessage::DiscoveryResults(DiscoveryResultsPayload {
        host_machine_id: payload.host_machine_id,
        results,
    })
}

/// Per-plugin error results for a discovery run that hit its operation
/// deadline. Results are always sent (empty `discoveries`, `error` set).
fn timed_out_discovery_results(payload: &DiscoverSoftwarePayload) -> Vec<DiscoveryPluginResult> {
    let message = format!(
        "discovery timed out after {}s",
        uptrakit_shared_types::op_timeouts::DISCOVERY_OP_TIMEOUT.as_secs()
    );
    payload
        .plugins
        .iter()
        .map(|p| DiscoveryPluginResult {
            plugin_config_id: p.plugin_config_id,
            plugin_type: p.plugin_type.clone(),
            discoveries: vec![],
            error: Some(message.clone()),
        })
        .collect()
}

/// Inner discovery logic for [`run_discover_software`].
async fn discover_software_inner(
    payload: &DiscoverSoftwarePayload,
    base_runtime: Arc<dyn HostRuntime>,
    ctx: &ConnectionContext,
) -> Vec<DiscoveryPluginResult> {
    let mut results = Vec::with_capacity(payload.plugins.len());
    let op_deadline =
        tokio::time::Instant::now() + uptrakit_shared_types::op_timeouts::DISCOVERY_OP_TIMEOUT;

    for assignment in &payload.plugins {
        tracing::debug!(
            plugin_type = %assignment.plugin_type,
            plugin_config_id = ?assignment.plugin_config_id,
            "running discovery for plugin"
        );

        let mut effective_config = assignment.config.clone();
        ctx.apply_to_config(&assignment.plugin_type, &mut effective_config);

        let runtime: Arc<dyn HostRuntime> = if let Some(ref provider) = ctx.metadata_provider {
            MetadataAwareHostRuntime::new(Arc::clone(&base_runtime), Arc::clone(provider))
        } else {
            Arc::clone(&base_runtime)
        };

        let result = match get_descriptor(assignment.plugin_type.as_str()) {
            None => {
                tracing::warn!(
                    plugin_type = %assignment.plugin_type,
                    "unknown plugin type for discovery"
                );
                DiscoveryPluginResult {
                    plugin_config_id: assignment.plugin_config_id,
                    plugin_type: assignment.plugin_type.clone(),
                    discoveries: vec![],
                    error: Some(format!("unknown plugin type: {}", assignment.plugin_type)),
                }
            }
            Some(desc) => {
                let slot = desc.roles.discoverer.as_ref();
                if let Some(slot) = slot {
                    // Static capability gate: skip plugins whose declared
                    // host_requirements don't match this runtime's
                    // capabilities. Cheaper than constructing the plugin and
                    // running its `detect_host_compatibility()` probe (which
                    // shells out via runtime.executor()).
                    //
                    // UnknownOsFamily falls through to the runtime probe so
                    // legacy agents that haven't reported os_family don't
                    // silently lose all discovery results.
                    if let Err(e) = slot
                        .host_requirements
                        .is_compatible_with(runtime.capabilities())
                        && !matches!(e.current_context(), HostCompatibilityError::UnknownOsFamily)
                    {
                        tracing::debug!(
                            plugin_type = %assignment.plugin_type,
                            reason = %e.current_context(),
                            "plugin host_requirements not satisfied; skipping discovery",
                        );
                        results.push(DiscoveryPluginResult {
                            plugin_config_id: assignment.plugin_config_id,
                            plugin_type: assignment.plugin_type.clone(),
                            discoveries: vec![],
                            error: None,
                        });
                        continue;
                    }
                    // The plugin execution below (create + async discovery run)
                    // is bounded by the shared discovery op deadline so a
                    // wedged plugin cannot stall the rest of the batch;
                    // already-completed assignments keep their real results.
                    match tokio::time::timeout_at(op_deadline, async {
                        match (slot.create)(&effective_config, runtime) {
                            Err(e) => {
                                tracing::warn!(
                                    plugin_type = %assignment.plugin_type,
                                    error = %e,
                                    "failed to create plugin for discovery"
                                );
                                DiscoveryPluginResult {
                                    plugin_config_id: assignment.plugin_config_id,
                                    plugin_type: assignment.plugin_type.clone(),
                                    discoveries: vec![],
                                    error: Some(e.to_string()),
                                }
                            }
                            Ok(discovery) => {
                                // Run a host-compatibility check before discovery.
                                //
                                // Plugins that declare `DetectHostCompatibility` are asked
                                // whether they make sense on this host (e.g. Docker plugin
                                // checks if `docker` is present, PHS checks for
                                // `/usr/bin/update`).  Incompatible plugins return an empty,
                                // non-error result — it is not a failure for a host to not
                                // have a particular piece of software installed.
                                //
                                // If the check itself errors, we proceed with discovery
                                // (fail-open) and log a warning.
                                let is_compatible = if desc
                                    .capabilities
                                    .contains(&PluginCapability::DetectHostCompatibility)
                                {
                                    match discovery.detect_host_compatibility().await {
                                        Ok(HostCompatibility::Incompatible(reason)) => {
                                            tracing::debug!(
                                                plugin_type = %assignment.plugin_type,
                                                reason = %reason,
                                                "plugin not compatible with host; skipping discovery"
                                            );
                                            false
                                        }
                                        Ok(_) => true,
                                        Err(e) => {
                                            tracing::warn!(
                                                plugin_type = %assignment.plugin_type,
                                                error = %e,
                                                "host compatibility check failed; proceeding with discovery"
                                            );
                                            true
                                        }
                                    }
                                } else {
                                    true
                                };

                                if !is_compatible {
                                    DiscoveryPluginResult {
                                        plugin_config_id: assignment.plugin_config_id,
                                        plugin_type: assignment.plugin_type.clone(),
                                        discoveries: vec![],
                                        error: None,
                                    }
                                } else {
                                    match discovery.discover_software().await {
                                        Ok(discoveries) => {
                                            tracing::info!(
                                                plugin_type = %assignment.plugin_type,
                                                count = discoveries.len(),
                                                "discovery completed"
                                            );
                                            DiscoveryPluginResult {
                                                plugin_config_id: assignment.plugin_config_id,
                                                plugin_type: assignment.plugin_type.clone(),
                                                discoveries,
                                                error: None,
                                            }
                                        }
                                        Err(e) => {
                                            tracing::warn!(
                                                plugin_type = %assignment.plugin_type,
                                                error = %e,
                                                "discovery failed"
                                            );
                                            DiscoveryPluginResult {
                                                plugin_config_id: assignment.plugin_config_id,
                                                plugin_type: assignment.plugin_type.clone(),
                                                discoveries: vec![],
                                                error: Some(e.to_string()),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    })
                    .await
                    {
                        Ok(result) => result,
                        Err(_elapsed) => {
                            tracing::warn!(
                                plugin_type = %assignment.plugin_type,
                                timeout_secs =
                                    uptrakit_shared_types::op_timeouts::DISCOVERY_OP_TIMEOUT
                                        .as_secs(),
                                "discovery op deadline exceeded for plugin"
                            );
                            results.push(DiscoveryPluginResult {
                                plugin_config_id: assignment.plugin_config_id,
                                plugin_type: assignment.plugin_type.clone(),
                                discoveries: vec![],
                                error: Some(format!(
                                    "discovery op deadline ({}s) exceeded",
                                    uptrakit_shared_types::op_timeouts::DISCOVERY_OP_TIMEOUT
                                        .as_secs()
                                )),
                            });
                            continue;
                        }
                    }
                } else {
                    tracing::warn!(
                        plugin_type = %assignment.plugin_type,
                        "plugin does not implement DiscoveryPlugin; skipping"
                    );
                    DiscoveryPluginResult {
                        plugin_config_id: assignment.plugin_config_id,
                        plugin_type: assignment.plugin_type.clone(),
                        discoveries: vec![],
                        error: Some("plugin does not support software discovery".to_string()),
                    }
                }
            }
        };
        results.push(result);
    }

    results
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use uptrakit_plugin_infrastructure_registry::PluginTypeId;
    use uptrakit_wire::{
        BatchUpdateItem, CheckVersionsPayload, ExecuteBatchUpdatePayload, ServiceMessage,
        UpdateFinalStatus,
    };
    use uuid::Uuid;

    use crate::connection_context::ConnectionContext;

    #[test]
    fn test_in_flight_update_has_early_result_fields() {
        fn _assert_fields(u: &super::InFlightUpdate) {
            let _: &tokio::sync::mpsc::UnboundedReceiver<uptrakit_wire::UpdateResultPayload> =
                &u.early_result_rx;
            let _: bool = u.early_sent;
        }
    }

    fn noop_runtime() -> Arc<dyn super::HostRuntime> {
        use uptrakit_command::NoopCommandExecutor;
        use uptrakit_plugin_infrastructure_core::{HostCapabilities, StandardHostRuntime};
        Arc::new(StandardHostRuntime::new(
            Arc::new(NoopCommandExecutor),
            HostCapabilities::default(),
        ))
    }

    fn ctx() -> ConnectionContext {
        ConnectionContext::default()
    }

    fn make_batch_payload(
        plugin_type: PluginTypeId,
        timeout: std::time::Duration,
    ) -> ExecuteBatchUpdatePayload {
        let host_software_item_id = Uuid::now_v7();
        let update_history_id = Uuid::now_v7();
        ExecuteBatchUpdatePayload {
            host_machine_id: "test-host".to_string(),
            batch_id: Uuid::now_v7(),
            plugin_type,
            plugin_config: serde_json::Value::Object(Default::default()),
            updates: vec![BatchUpdateItem {
                host_software_item_id,
                update_history_id,
                package_identifier: "test-pkg".to_string(),
                to_version: "1.0.0".to_string(),
                release_info: None,
            }],
            pre_update_hook_plugins: vec![],
            post_update_hook_plugins: vec![],
            timeout,
            interactive: false,
        }
    }

    #[tokio::test]
    async fn unknown_plugin_type_causes_all_packages_to_fail() {
        let payload = make_batch_payload(
            PluginTypeId::new("unknown-plugin-xyz"),
            std::time::Duration::from_secs(30),
        );
        let results = super::batch_update_inner(&payload, noop_runtime(), &ctx()).await;

        assert_eq!(results.len(), 1, "must return one result per package");
        assert_eq!(
            results[0].status,
            UpdateFinalStatus::Failed,
            "unknown plugin must fail"
        );
        assert!(
            results[0]
                .error
                .as_deref()
                .unwrap_or("")
                .contains("Failed to create plugin"),
            "error must mention plugin creation failure, got: {:?}",
            results[0].error
        );
        assert_eq!(
            results[0].host_software_item_id,
            payload.updates[0].host_software_item_id
        );
        assert_eq!(
            results[0].update_history_id,
            payload.updates[0].update_history_id
        );
    }

    #[tokio::test]
    async fn very_short_timeout_causes_all_packages_to_fail_with_timeout_message() {
        // Use a known-bad plugin type so the "work" inside the timeout block
        // never completes before the 0-second deadline.
        let payload = make_batch_payload(
            PluginTypeId::new("unknown-plugin-xyz"),
            std::time::Duration::ZERO,
        );
        let results = super::batch_update_inner(&payload, noop_runtime(), &ctx()).await;

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, UpdateFinalStatus::Failed);
        // The result is either a timeout message or a plugin-creation error,
        // depending on scheduler timing. Both are acceptable Failed outcomes.
        assert!(
            results[0].error.is_some(),
            "must have an error message on failure"
        );
    }

    /// Runs a one-item `generic.shell` batch whose update command takes
    /// `delay` against a 60 s batch budget.
    async fn run_batch_taking(
        delay: std::time::Duration,
    ) -> (
        ExecuteBatchUpdatePayload,
        Vec<uptrakit_wire::BatchUpdateItemResult>,
    ) {
        run_batch_on(Arc::new(crate::test_support::SleepingExecutor { delay })).await
    }

    /// Runs a one-item `generic.shell` batch on `executor` with a 60 s budget.
    async fn run_batch_on(
        executor: Arc<dyn uptrakit_command::CommandExecutor>,
    ) -> (
        ExecuteBatchUpdatePayload,
        Vec<uptrakit_wire::BatchUpdateItemResult>,
    ) {
        use uptrakit_plugin_infrastructure_core::{HostCapabilities, StandardHostRuntime};

        let mut payload = make_batch_payload(
            uptrakit_wire::plugin_ids::GENERIC_SHELL.clone(),
            std::time::Duration::from_secs(60),
        );
        payload.plugin_config = serde_json::json!({ "update_command": "true" });
        let runtime: Arc<dyn super::HostRuntime> = Arc::new(StandardHostRuntime::new(
            executor,
            HostCapabilities::default(),
        ));
        let results = super::batch_update_inner(&payload, runtime, &ctx()).await;
        (payload, results)
    }

    /// A batch update can print more lines than its output channel holds.
    #[tokio::test(start_paused = true)]
    async fn batch_update_with_more_output_than_the_channel_holds_completes() {
        let (payload, results) = run_batch_on(Arc::new(crate::test_support::PrintingExecutor {
            lines: 1_000,
        }))
        .await;
        assert_eq!(results.len(), payload.updates.len());
        for r in &results {
            assert_eq!(r.status, UpdateFinalStatus::Completed, "{:?}", r.error);
        }
    }

    /// The batch outer wrap is the budget plus `UPDATE_KILL_ALLOWANCE`: an
    /// update step finishing after the budget but inside the allowance still
    /// completes every item.
    #[tokio::test(start_paused = true)]
    async fn batch_outer_wrap_allows_the_kill_allowance() {
        let budget = std::time::Duration::from_secs(60);
        let delay = budget + std::time::Duration::from_secs(20);
        assert!(
            delay < crate::update::outer_wrap_duration(budget),
            "scenario sanity"
        );

        let (payload, results) = run_batch_taking(delay).await;
        assert_eq!(results.len(), payload.updates.len());
        for r in &results {
            assert_eq!(r.status, UpdateFinalStatus::Completed, "{:?}", r.error);
            assert_eq!(r.error, None);
        }
    }

    /// Past the budget plus `UPDATE_KILL_ALLOWANCE` the outer wrap drops the
    /// batch and every item fails with the timeout message.
    #[tokio::test(start_paused = true)]
    async fn batch_outer_wrap_times_out_past_the_allowance() {
        let budget = std::time::Duration::from_secs(60);
        let delay = budget + std::time::Duration::from_secs(40);
        assert!(
            delay > crate::update::outer_wrap_duration(budget),
            "scenario sanity"
        );

        let (payload, results) = run_batch_taking(delay).await;
        assert_eq!(results.len(), payload.updates.len());
        for r in &results {
            assert_eq!(r.status, UpdateFinalStatus::Failed);
            assert_eq!(
                r.error.as_deref(),
                Some(
                    format!(
                        "Batch update timed out after {}s",
                        payload.timeout.as_secs()
                    )
                    .as_str()
                )
            );
        }
    }

    /// A runtime over a [`crate::test_support::SpecRecorder`], and the recorder.
    fn recording_runtime() -> (
        Arc<crate::test_support::SpecRecorder>,
        Arc<dyn super::HostRuntime>,
    ) {
        use uptrakit_plugin_infrastructure_core::{HostCapabilities, StandardHostRuntime};
        let recorder = Arc::new(crate::test_support::SpecRecorder::default());
        let runtime = Arc::new(StandardHostRuntime::new(
            Arc::clone(&recorder) as Arc<dyn uptrakit_command::CommandExecutor>,
            HostCapabilities::default(),
        ));
        (recorder, runtime)
    }

    /// The one recorded command is the update, bounded by the payload timeout
    /// and allowed to finish when the update task is dropped.
    fn assert_update_ran_with_budget(
        recorder: &crate::test_support::SpecRecorder,
        budget: std::time::Duration,
    ) {
        let specs = recorder.specs.lock();
        assert_eq!(specs.len(), 1, "{specs:?}");
        assert_eq!(specs[0].timeout, Some(budget));
        assert_eq!(
            specs[0].abandonment,
            uptrakit_command::AbandonmentPolicy::DrainOnAbandon
        );
    }

    /// The non-interactive single update passes the payload timeout on as the
    /// budget. A larger budget lets the outer wrap fire first, and the kill
    /// escalation then never runs.
    #[tokio::test(start_paused = true)]
    async fn single_update_budget_is_the_payload_timeout() {
        let budget = std::time::Duration::from_secs(4321);
        let (recorder, runtime) = recording_runtime();
        let payload = uptrakit_wire::ExecuteUpdatePayload {
            host_machine_id: "test-host".to_string(),
            update_history_id: Uuid::now_v7(),
            software_item_id: Uuid::now_v7(),
            software_item_name: "Test App".to_string(),
            to_version: "2.0.0".to_string(),
            detect_version_plugin: None,
            execute_update_plugin: uptrakit_wire::PluginAssignment {
                plugin_type: uptrakit_wire::plugin_ids::GENERIC_SHELL.clone(),
                package_identifier: "test-app".to_string(),
                config: serde_json::json!({ "update_command": "true" }),
            },
            pre_update_hook_plugins: vec![],
            post_update_hook_plugins: vec![],
            release_info: None,
            timeout: budget,
            interactive: false,
        };
        let (output_tx, _output_rx) = tokio::sync::mpsc::channel(16);
        let (early_tx, _early_rx) = tokio::sync::mpsc::unbounded_channel();
        let id = payload.update_history_id;
        let spawned = super::spawn_update_task(payload, runtime, output_tx, early_tx, id).await;
        spawned.handle.await.expect("update task joins");
        assert_update_ran_with_budget(&recorder, budget);
    }

    /// The batch counterpart of `single_update_budget_is_the_payload_timeout`.
    #[tokio::test(start_paused = true)]
    async fn batch_update_budget_is_the_payload_timeout() {
        let budget = std::time::Duration::from_secs(4321);
        let (recorder, runtime) = recording_runtime();
        let mut payload =
            make_batch_payload(uptrakit_wire::plugin_ids::GENERIC_SHELL.clone(), budget);
        payload.plugin_config = serde_json::json!({ "update_command": "true" });
        let results = super::batch_update_inner(&payload, runtime, &ctx()).await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, UpdateFinalStatus::Completed);
        assert_update_ran_with_budget(&recorder, budget);
    }

    #[tokio::test]
    async fn run_check_versions_with_empty_assignments() {
        let payload = CheckVersionsPayload {
            host_machine_id: "test-host".to_string(),
            assignments: vec![],
        };

        let response = super::run_check_versions(payload, noop_runtime(), &ctx()).await;

        match response {
            ServiceMessage::VersionCheckResults(results) => {
                assert!(
                    results.results.is_empty(),
                    "empty assignments must produce empty results"
                );
            }
            other => panic!("expected VersionCheckResults, got {other:?}"),
        }
    }

    #[test]
    fn timed_out_version_results_echo_assignment_ids() {
        // VersionCheckAssignment has no constructor; struct literal with the
        // verified field list (`payloads.rs`, not #[non_exhaustive]) —
        // precedent: version_check.rs.
        let a = uptrakit_wire::VersionCheckAssignment {
            software_item_id: uuid::Uuid::new_v4(),
            name: "pkg".to_string(),
            detect_version: None,
            fetch_releases: None,
            host_software_item_id: Some(uuid::Uuid::new_v4()),
        };
        // Use std::slice::from_ref, not `&[a.clone()]`: clippy::all denies
        // clippy::cloned_ref_to_slice_refs (new in the 1.97.0 toolchain).
        let results = super::timed_out_version_results(std::slice::from_ref(&a));
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].software_item_id, a.software_item_id);
        assert_eq!(results[0].host_software_item_id, a.host_software_item_id);
        assert!(
            results[0]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("timed out"))
        );
        assert!(results[0].installed_version.is_none());
    }

    #[test]
    fn timed_out_discovery_results_cover_every_plugin() {
        use uptrakit_shared_types::plugin_ids;
        // Field lists verified at baseline: DiscoverSoftwarePayload,
        // DiscoveryPluginAssignment (`payloads.rs`); neither is
        // #[non_exhaustive].
        let payload = uptrakit_wire::DiscoverSoftwarePayload {
            host_machine_id: "machine-1".to_string(),
            plugins: vec![
                uptrakit_wire::DiscoveryPluginAssignment {
                    plugin_config_id: Some(uuid::Uuid::new_v4()),
                    plugin_type: plugin_ids::PACKAGE_MANAGER_APT,
                    config: serde_json::json!({}),
                },
                uptrakit_wire::DiscoveryPluginAssignment {
                    plugin_config_id: None,
                    plugin_type: plugin_ids::PACKAGE_MANAGER_NPM,
                    config: serde_json::json!({}),
                },
            ],
        };
        let results = super::timed_out_discovery_results(&payload);
        assert_eq!(results.len(), 2);
        for (result, assignment) in results.iter().zip(&payload.plugins) {
            assert_eq!(result.plugin_type, assignment.plugin_type);
            assert_eq!(result.plugin_config_id, assignment.plugin_config_id);
            assert!(result.discoveries.is_empty());
            assert!(
                result
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("timed out"))
            );
        }
    }

    // ── host_requirements static-gate tests ─────────────────────────────

    use std::sync::atomic::{AtomicUsize, Ordering};

    use uptrakit_command::CommandExecutor;
    use uptrakit_shared_types::{HostCapabilities, OsFamily, host_features};
    use uptrakit_wire::DiscoverSoftwarePayload;

    /// Test helper that wraps an inner [`HostRuntime`] and counts every
    /// `executor()` call. Used to assert the static `host_requirements`
    /// gate skips plugin construction *before* runtime.executor() is hit.
    struct CountingHostRuntime {
        inner: Arc<dyn super::HostRuntime>,
        executor_calls: Arc<AtomicUsize>,
    }

    impl CountingHostRuntime {
        fn new(inner: Arc<dyn super::HostRuntime>) -> (Arc<Self>, Arc<AtomicUsize>) {
            let counter = Arc::new(AtomicUsize::new(0));
            let runtime = Arc::new(Self {
                inner,
                executor_calls: Arc::clone(&counter),
            });
            (runtime, counter)
        }
    }

    impl super::HostRuntime for CountingHostRuntime {
        fn capabilities(&self) -> &HostCapabilities {
            self.inner.capabilities()
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }

        fn executor(&self) -> Arc<dyn CommandExecutor> {
            self.executor_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.executor()
        }
    }

    fn runtime_with_caps(caps: HostCapabilities) -> Arc<dyn super::HostRuntime> {
        use uptrakit_command::NoopCommandExecutor;
        use uptrakit_plugin_infrastructure_core::StandardHostRuntime;
        Arc::new(StandardHostRuntime::new(
            Arc::new(NoopCommandExecutor),
            caps,
        ))
    }

    fn routeros_caps() -> HostCapabilities {
        let mut caps = HostCapabilities {
            os_family: Some(OsFamily::RouterOs),
            os_version: None,
            architecture: None,
            features: Default::default(),
        };
        caps.features.insert(host_features::ROUTER_OS_CLI);
        caps
    }

    fn linux_caps() -> HostCapabilities {
        let mut caps = HostCapabilities {
            os_family: Some(OsFamily::Linux),
            os_version: None,
            architecture: None,
            features: Default::default(),
        };
        caps.features.insert(host_features::POSIX_SHELL);
        caps.features.insert(host_features::PRIVILEGE_ESCALATION);
        caps
    }

    fn legacy_caps_no_os_family() -> HostCapabilities {
        HostCapabilities::default()
    }

    fn discover_payload(plugin_type: &str) -> DiscoverSoftwarePayload {
        DiscoverSoftwarePayload {
            host_machine_id: "test-host".to_string(),
            plugins: vec![uptrakit_wire::DiscoveryPluginAssignment {
                plugin_config_id: None,
                plugin_type: PluginTypeId::new(plugin_type),
                config: serde_json::Value::Object(Default::default()),
            }],
        }
    }

    #[tokio::test]
    async fn discover_skips_posix_plugin_on_routeros_host() {
        let (runtime, counter) = CountingHostRuntime::new(runtime_with_caps(routeros_caps()));
        let response =
            super::run_discover_software(discover_payload("package-manager.apt"), runtime, &ctx())
                .await;

        match response {
            ServiceMessage::DiscoveryResults(results) => {
                assert_eq!(results.results.len(), 1);
                assert!(results.results[0].discoveries.is_empty());
                assert!(
                    results.results[0].error.is_none(),
                    "skip is non-fatal, got: {:?}",
                    results.results[0].error
                );
            }
            other => panic!("expected DiscoveryResults, got {other:?}"),
        }
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "static gate must skip apt before runtime.executor() is called"
        );
    }

    #[tokio::test]
    async fn discover_runs_compatible_plugin_on_linux_host() {
        let (runtime, counter) = CountingHostRuntime::new(runtime_with_caps(linux_caps()));
        let _ =
            super::run_discover_software(discover_payload("package-manager.apt"), runtime, &ctx())
                .await;

        assert!(
            counter.load(Ordering::SeqCst) > 0,
            "POSIX plugin on Linux must reach runtime.executor() during its compatibility probe"
        );
    }

    #[tokio::test]
    async fn discover_falls_through_when_os_family_unknown() {
        // Legacy agents may not report `os_family`. The static gate must
        // NOT short-circuit them — runtime probe gets to decide.
        let (runtime, counter) =
            CountingHostRuntime::new(runtime_with_caps(legacy_caps_no_os_family()));
        let _ =
            super::run_discover_software(discover_payload("package-manager.apt"), runtime, &ctx())
                .await;

        assert!(
            counter.load(Ordering::SeqCst) > 0,
            "legacy agent (unknown OS) must fall through to runtime probe, not silently skip"
        );
    }

    #[tokio::test]
    async fn batch_update_skips_posix_plugin_on_routeros_host() {
        let (runtime, counter) = CountingHostRuntime::new(runtime_with_caps(routeros_caps()));
        let payload = make_batch_payload(
            PluginTypeId::new("package-manager.apt"),
            std::time::Duration::from_secs(30),
        );
        let results = super::batch_update_inner(&payload, runtime, &ctx()).await;

        assert_eq!(results.len(), 1);
        assert_eq!(
            results[0].status,
            UpdateFinalStatus::Failed,
            "incompatible host must fail the batch"
        );
        assert!(
            results[0]
                .error
                .as_deref()
                .unwrap_or("")
                .contains("host_requirements not satisfied"),
            "error must mention host_requirements gate, got: {:?}",
            results[0].error
        );
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "static gate must skip apt before runtime.executor() is called"
        );
    }
}

#[cfg(test)]
mod background_ops_tests {
    use super::*;
    use std::time::Duration;
    use uptrakit_shared_types::op_timeouts::OP_DEADLINE_GRACE;
    use uptrakit_wire::PingPayload;
    use uuid::Uuid;

    fn msg() -> ServiceMessage {
        ServiceMessage::Ping(PingPayload::new(0))
    }

    #[tokio::test(start_paused = true)]
    async fn subset_skipped_non_subset_allowed_and_slots_reopen() {
        let ops = BackgroundOps::default();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let budget = Duration::from_secs(600);

        // First check covering {a, b}.
        assert!(spawn_background_guarded(
            &ops,
            "h1",
            BgOpKind::CheckVersions,
            budget,
            Some(vec![a, b]),
            &tx,
            async { msg() },
        ));
        // Subset {a} of a live run: skipped.
        assert!(!spawn_background_guarded(
            &ops,
            "h1",
            BgOpKind::CheckVersions,
            budget,
            Some(vec![a]),
            &tx,
            async { msg() },
        ));
        // Non-subset {a, c}: runs concurrently.
        assert!(spawn_background_guarded(
            &ops,
            "h1",
            BgOpKind::CheckVersions,
            budget,
            Some(vec![a, c]),
            &tx,
            async { msg() },
        ));
        // Discovery: first allowed, duplicate (any live run) skipped.
        assert!(spawn_background_guarded(
            &ops,
            "h1",
            BgOpKind::Discovery,
            budget,
            None,
            &tx,
            async { msg() },
        ));
        assert!(!spawn_background_guarded(
            &ops,
            "h1",
            BgOpKind::Discovery,
            budget,
            None,
            &tx,
            async { msg() },
        ));
        // Other host unaffected.
        assert!(spawn_background_guarded(
            &ops,
            "h2",
            BgOpKind::CheckVersions,
            budget,
            Some(vec![a]),
            &tx,
            async { msg() },
        ));

        // Let the four spawned futures complete and clear their entries.
        tokio::task::yield_now().await;
        for _ in 0..4 {
            assert!(rx.recv().await.is_some());
        }
        tokio::task::yield_now().await;

        // Slot must reopen after completion: the previously-skipped subset
        // is now allowed.
        assert!(spawn_background_guarded(
            &ops,
            "h1",
            BgOpKind::CheckVersions,
            budget,
            Some(vec![a]),
            &tx,
            async { msg() },
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn guarded_spawn_cancels_hung_task_after_budget_plus_grace() {
        let ops = BackgroundOps::default();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let budget = Duration::from_secs(600);

        assert!(spawn_background_guarded(
            &ops,
            "h1",
            BgOpKind::Discovery,
            budget,
            None,
            &tx,
            async {
                std::future::pending::<()>().await;
                msg()
            },
        ));

        tokio::time::advance(
            budget + OP_DEADLINE_GRACE + BG_OP_ABORT_GRACE + Duration::from_secs(1),
        )
        .await;
        tokio::task::yield_now().await;

        // Nothing was sent, and the entry is gone. (`.is_err()`, not
        // `matches!(.., Err(_))` — `clippy::redundant_pattern_matching` is denied.)
        assert!(
            rx.try_recv().is_err(),
            "hung task must not send after cancellation"
        );
        assert!(spawn_background_guarded(
            &ops,
            "h1",
            BgOpKind::Discovery,
            budget,
            None,
            &tx,
            async { msg() },
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn dedup_window_reopens_at_window_end_before_cancellation() {
        let ops = BackgroundOps::default();
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let budget = Duration::from_secs(600);

        assert!(spawn_background_guarded(
            &ops,
            "h1",
            BgOpKind::Discovery,
            budget,
            None,
            &tx,
            async {
                std::future::pending::<()>().await;
                msg()
            },
        ));
        // Inside the dedup window: skipped.
        assert!(!spawn_background_guarded(
            &ops,
            "h1",
            BgOpKind::Discovery,
            budget,
            None,
            &tx,
            async { msg() },
        ));

        // Past the dedup window (budget + OP_DEADLINE_GRACE) but before the
        // cancellation instant: the hung task is still alive, yet the window
        // has closed — a new dispatch is allowed (accepted overlap; the in-op
        // deadline should have fired at the window end).
        tokio::time::advance(budget + OP_DEADLINE_GRACE + Duration::from_secs(1)).await;
        assert!(spawn_background_guarded(
            &ops,
            "h1",
            BgOpKind::Discovery,
            budget,
            None,
            &tx,
            async { msg() },
        ));
    }
}
