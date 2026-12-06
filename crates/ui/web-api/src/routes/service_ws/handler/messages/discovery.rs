use std::collections::hash_map::Entry;
use std::sync::Arc;

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use uptrakit_shared_db::entity::{host, service, service_host};
use uptrakit_shared_types::PluginTypeId;
use uptrakit_wire::report_tracker::{
    PageOutcome, PluginDiscoveryOutcome, ReportTracker, merge_plugin_outcome,
};
use uptrakit_wire::{DiscoveryResultsPayload, ReportPagination};

use crate::AppState;
use crate::notifications::events::{NotificationEvent, NotificationEventDetails};
use crate::queries::autodiscovery::DiscoveryOverrideConflict;

use super::ProcessorResponse;
use super::emit_service_inventory_audit;

/// Find the host linked to a service that matches the given `machine_id`.
///
/// Iterates the provided service-host links and queries the DB for each
/// until a matching, non-deactivated host is found.
async fn find_linked_host_by_machine_id(
    db: &sea_orm::DatabaseConnection,
    links: &[service_host::Model],
    machine_id: &str,
) -> Option<uuid::Uuid> {
    for link in links {
        if let Ok(Some(h)) = host::Entity::find_by_id(link.host_id)
            .filter(host::Column::MachineId.eq(machine_id))
            .filter(host::Column::DeactivatedAt.is_null())
            .one(db)
            .await
        {
            return Some(h.id);
        }
    }
    None
}

/// Build one `DiscoveryOverrideConflict` notification event per conflict.
/// `host_name` is `None` when the host-name lookup failed or found no row;
/// the events are still produced.
#[must_use]
pub(super) fn conflict_notification_events(
    tenant_id: uuid::Uuid,
    host_id: uuid::Uuid,
    host_name: Option<String>,
    conflicts: Vec<DiscoveryOverrideConflict>,
) -> Vec<NotificationEvent> {
    conflicts
        .into_iter()
        .map(|conflict| {
            let mut event = NotificationEvent::new(
                tenant_id,
                NotificationEventDetails::DiscoveryOverrideConflict {
                    role: conflict.role,
                    key: conflict.key,
                    proposed_value: conflict.proposed_value,
                    stored_value: conflict.stored_value,
                },
            );
            event.host_id = Some(host_id);
            event.host_name = host_name.clone();
            event.software_item_id = Some(conflict.software_item_id);
            event.software_item_name = Some(conflict.software_item_name);
            event.plugin_type = Some(conflict.plugin_type);
            event
        })
        .collect()
}

/// Log one `warn!` per discovery override conflict (stored value wins).
fn log_override_conflicts(conflicts: &[DiscoveryOverrideConflict]) {
    for conflict in conflicts {
        tracing::warn!(
            software_item_id = %conflict.software_item_id,
            plugin_type = %conflict.plugin_type,
            role = %conflict.role,
            key = %conflict.key,
            proposed = %conflict.proposed_value,
            stored = %conflict.stored_value,
            "Software Discovery override conflicts with stored plugin config; keeping stored value"
        );
    }
}

/// Process a single discovery page for a known host.
///
/// Calls [`process_discovery_results`] and, on the final page, dispatches a
/// [`NotificationEventDetails::NewSoftwareDiscovered`] notification when at
/// least one item was found, plus deduplicated
/// [`NotificationEventDetails::DiscoveryFailed`] notifications for plugin
/// types whose failure episode starts with this report.
async fn process_discovery_page_for_host(
    state: &Arc<AppState>,
    svc: &service::Model,
    host_id: uuid::Uuid,
    payload: DiscoveryResultsPayload,
    page_outcome: PageOutcome,
    pagination: Option<&ReportPagination>,
    report_tracker: &mut ReportTracker,
) -> bool {
    let this_page_count: u32 = payload
        .results
        .iter()
        .filter(|r| r.error.is_none())
        .map(|r| r.discoveries.len() as u32)
        .sum();

    // Per-plugin outcomes of this page, captured before the payload moves
    // into `process_discovery_results`. `PluginDiscoveryOutcome::failed`
    // truncates the wire error to the tracker's retained-error budget.
    //
    // This is a `Vec`, NOT a map: `discover_software_inner`
    // (agent-core/src/client.rs) emits one `DiscoveryPluginResult` per
    // ASSIGNMENT, so two assignments can share a `plugin_type` (different
    // `plugin_config_id`) with mixed outcomes on one page. Both rows must
    // survive here and be folded through `merge_plugin_outcome` (Failed
    // precedence) at the consumption sites below. Collapsing same-type rows
    // into a `HashMap` here would be last-write-wins and could drop a real
    // failure when a success row is ordered after it — do not do that.
    let this_page_outcomes: Vec<(PluginTypeId, PluginDiscoveryOutcome)> = payload
        .results
        .iter()
        .map(|r| {
            let outcome = match &r.error {
                Some(error) => PluginDiscoveryOutcome::failed(error),
                None => PluginDiscoveryOutcome::Succeeded,
            };
            (r.plugin_type.clone(), outcome)
        })
        .collect();

    let conflicts = match crate::queries::autodiscovery::process_discovery_results(
        state.db(),
        &state.audit_emitter,
        svc.id,
        svc.tenant_id,
        host_id,
        state.plugin.plugin_ops.as_ref(),
        payload,
    )
    .await
    {
        Ok(conflicts) => conflicts,
        Err(e) => {
            tracing::warn!(
                error = %e,
                service_id = %svc.id,
                "failed to process discovery results"
            );
            return false;
        }
    };

    log_override_conflicts(&conflicts);

    if !conflicts.is_empty() {
        let host_name = uptrakit_web_api_queries::TenantDb::new(state.db().clone(), svc.tenant_id)
            .find_by_id::<host::Entity, _>(host_id)
            .one(state.db())
            .await
            .inspect_err(|e| {
                tracing::warn!(
                    error = %e,
                    %host_id,
                    "host name lookup for conflict notifications failed"
                );
            })
            .ok()
            .flatten()
            .map(|h| h.hostname.clone());
        for event in conflict_notification_events(svc.tenant_id, host_id, host_name, conflicts) {
            state.notification.notification_dispatcher.dispatch(event);
        }
    }

    // Fire software-item lifecycle plugins on newly discovered items that may
    // benefit from enrichment (e.g. icon assignment from Dashboard Icons).
    enrich_discovered_items(state, svc).await;

    match page_outcome {
        PageOutcome::Final {
            accumulated_discovered_count,
            accumulated_plugin_outcomes,
        } => {
            let total_discovered = accumulated_discovered_count.saturating_add(this_page_count);

            // The tracker returns outcomes of PRIOR pages only (empty for
            // single-page and non-paginated reports); merge this page's
            // outcomes on top with the same error precedence.
            let mut report_outcomes = accumulated_plugin_outcomes;
            for (plugin_type, outcome) in this_page_outcomes {
                merge_plugin_outcome(&mut report_outcomes, plugin_type, outcome);
            }

            // Failure-episode dedup per (host, plugin type): emit only when
            // an episode starts; a changed message updates the stored string
            // without a re-emit; a same-type success closes the episode.
            // Decisions are computed under the write guard, which is dropped
            // before any await and before dispatching.
            let mut failures_to_emit: Vec<(PluginTypeId, String)> = Vec::new();
            {
                let mut episodes = state.notification.discovery_failure_episodes.write();
                for (plugin_type, outcome) in &report_outcomes {
                    let key = (host_id, plugin_type.clone());
                    match outcome {
                        PluginDiscoveryOutcome::Failed(error) => match episodes.entry(key) {
                            Entry::Vacant(slot) => {
                                slot.insert(error.clone());
                                failures_to_emit.push((plugin_type.clone(), error.clone()));
                            }
                            Entry::Occupied(mut slot) => {
                                slot.insert(error.clone());
                            }
                        },
                        PluginDiscoveryOutcome::Succeeded => {
                            episodes.remove(&key);
                        }
                    }
                }
            }

            if total_discovered > 0 || !failures_to_emit.is_empty() {
                let host_name = host::Entity::find_by_id(host_id)
                    .one(state.db())
                    .await
                    .ok()
                    .flatten()
                    .map(|h| h.hostname.clone());

                if total_discovered > 0 {
                    let mut event = NotificationEvent::new(
                        svc.tenant_id,
                        NotificationEventDetails::NewSoftwareDiscovered {
                            discovered_count: total_discovered,
                        },
                    );
                    event.host_id = Some(host_id);
                    event.host_name = host_name.clone();
                    state.notification.notification_dispatcher.dispatch(event);
                }

                for (plugin_type, error) in failures_to_emit {
                    let mut event = NotificationEvent::new(
                        svc.tenant_id,
                        NotificationEventDetails::DiscoveryFailed { error },
                    );
                    event.host_id = Some(host_id);
                    event.host_name = host_name.clone();
                    event.plugin_type = Some(plugin_type.to_string());
                    state.notification.notification_dispatcher.dispatch(event);
                }
            }
        }
        PageOutcome::Pending => {
            if let Some(p) = pagination {
                report_tracker.add_discovered_count(p.report_id, this_page_count);
                report_tracker.add_plugin_outcomes(p.report_id, this_page_outcomes);
            }
        }
    }

    true
}

/// Handle a `DiscoveryResults` message: find host, process results.
#[tracing::instrument(skip_all, fields(%service_id, host_machine_id = %payload.host_machine_id))]
pub(in super::super) async fn handle_discovery_results(
    state: &Arc<AppState>,
    service_id: uuid::Uuid,
    payload: DiscoveryResultsPayload,
    pagination: Option<&ReportPagination>,
    report_tracker: &mut ReportTracker,
) -> ProcessorResponse {
    tracing::debug!(
        %service_id,
        host_machine_id = %payload.host_machine_id,
        results = payload.results.len(),
        page = pagination.map(|p| p.page),
        total_pages = pagination.map(|p| p.total_pages),
        "received DiscoveryResults"
    );

    let service_model = match service::Entity::find_by_id(service_id)
        .one(state.db())
        .await
    {
        Ok(Some(svc)) => svc,
        Ok(None) => {
            tracing::warn!(
                %service_id,
                "service not found for DiscoveryResults"
            );
            return ProcessorResponse::cont();
        }
        Err(e) => {
            tracing::warn!(
                %service_id,
                error = %e,
                "failed to resolve service for DiscoveryResults"
            );
            return ProcessorResponse::cont();
        }
    };

    let plugin_results = payload.results.len() as u32;
    let discovered_items_reported: u32 = payload
        .results
        .iter()
        .filter(|result| result.error.is_none())
        .map(|result| result.discoveries.len() as u32)
        .sum();

    // Determine whether this is the final page (or a non-paginated message).
    let page_outcome = if let Some(p) = pagination {
        match report_tracker.register_page(p.report_id, p.page, p.total_pages) {
            Ok(outcome) => outcome,
            Err(e) => {
                tracing::warn!(
                    %service_id,
                    error = %e,
                    "invalid pagination for DiscoveryResults"
                );
                emit_service_inventory_audit(
                    state,
                    &service_model,
                    uptrakit_audit_log::AuditActionType::HOST_DISCOVER,
                    uptrakit_audit_log::AuditOutcome::ValidationFailed,
                    Some((
                        "service",
                        service_model.id.to_string(),
                        Some(service_model.friendly_name.clone()),
                    )),
                    serde_json::json!({
                        "reason_code": "invalid_pagination",
                        "host_machine_id": payload.host_machine_id,
                        "plugin_results": plugin_results,
                        "discovered_items_reported": discovered_items_reported,
                        "page": p.page,
                        "total_pages": p.total_pages,
                        "report_id": p.report_id,
                    }),
                );
                return ProcessorResponse::cont();
            }
        }
    } else {
        // Non-paginated: treat as final (and only) page.
        PageOutcome::Final {
            accumulated_discovered_count: 0,
            accumulated_plugin_outcomes: std::collections::HashMap::new(),
        }
    };

    let links = service_host::Entity::find()
        .filter(service_host::Column::ServiceId.eq(service_id))
        .all(state.db())
        .await
        .unwrap_or_default();

    let host_machine_id = payload.host_machine_id.clone();
    match find_linked_host_by_machine_id(state.db(), &links, &host_machine_id).await {
        Some(host_id) => {
            let processed = process_discovery_page_for_host(
                state,
                &service_model,
                host_id,
                payload,
                page_outcome,
                pagination,
                report_tracker,
            )
            .await;
            let host_display = host::Entity::find_by_id(host_id)
                .one(state.db())
                .await
                .ok()
                .flatten()
                .map(|host| host.friendly_name);

            if !processed || discovered_items_reported > 0 {
                emit_service_inventory_audit(
                    state,
                    &service_model,
                    uptrakit_audit_log::AuditActionType::HOST_DISCOVER,
                    if processed {
                        uptrakit_audit_log::AuditOutcome::Success
                    } else {
                        uptrakit_audit_log::AuditOutcome::Failed
                    },
                    Some(("host", host_id.to_string(), host_display)),
                    serde_json::json!({
                        "host_machine_id": host_machine_id,
                        "plugin_results": plugin_results,
                        "discovered_items_reported": discovered_items_reported,
                        "paginated": pagination.is_some(),
                        "page": pagination.map(|p| p.page),
                        "total_pages": pagination.map(|p| p.total_pages),
                        "reason_code": if processed {
                            serde_json::Value::Null
                        } else {
                            serde_json::Value::String("process_discovery_results_failed".to_string())
                        },
                    }),
                );
            }
        }
        None => {
            tracing::warn!(
                %service_id,
                host_machine_id = %host_machine_id,
                "received DiscoveryResults for unknown host machine_id"
            );
            emit_service_inventory_audit(
                state,
                &service_model,
                uptrakit_audit_log::AuditActionType::HOST_DISCOVER,
                uptrakit_audit_log::AuditOutcome::Denied,
                Some((
                    "service",
                    service_model.id.to_string(),
                    Some(service_model.friendly_name.clone()),
                )),
                serde_json::json!({
                    "reason_code": "unknown_host_machine_id",
                    "host_machine_id": host_machine_id,
                    "plugin_results": plugin_results,
                    "discovered_items_reported": discovered_items_reported,
                    "paginated": pagination.is_some(),
                    "page": pagination.map(|p| p.page),
                    "total_pages": pagination.map(|p| p.total_pages),
                }),
            );
        }
    }

    ProcessorResponse::cont()
}

// ---------------------------------------------------------------------------
// Software-item lifecycle enrichment (post-discovery)
// ---------------------------------------------------------------------------

/// After discovery results are processed, fire lifecycle plugins on featured
/// icon-less items. This is a best-effort operation — errors on individual
/// items are logged but never propagate.
pub(super) async fn enrich_discovered_items(state: &AppState, service_model: &service::Model) {
    let tenant_id = service_model.tenant_id;
    let items =
        crate::queries::software_items::load_items_needing_enrichment(state.db(), tenant_id).await;

    let lifecycle_ctx = match crate::queries::plugin_type_settings::preload_lifecycle_type_settings(
        state.db(),
        tenant_id,
        state.plugin.plugin_ops.as_ref(),
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(e) => {
            tracing::warn!(
                error = %e,
                %tenant_id,
                "failed to preload lifecycle type settings; using defaults"
            );
            uptrakit_plugin_infrastructure_registry::SoftwareItemLifecycleContext::default()
        }
    };

    tracing::debug!(%tenant_id, count = items.len(), "lifecycle enrichment loaded items");
    let examined_count = items.len() as u32;
    let mut patch_attempt_count = 0u32;
    let mut patched_count = 0u32;
    let mut patch_failed_count = 0u32;

    for item in items {
        let event = uptrakit_plugin_infrastructure_registry::SoftwareItemCreatedEvent::new(
            item.id,
            item.tenant_id,
            item.name.clone(),
            item.featured,
            item.icon_url.clone(),
        );
        match state
            .plugin
            .plugin_ops
            .on_software_item_created(&event, &lifecycle_ctx)
            .await
        {
            Some(patch) => {
                patch_attempt_count += 1;
                if let Err(e) = crate::queries::software_items::apply_software_item_patch(
                    state.db(),
                    item.id,
                    &patch,
                )
                .await
                {
                    tracing::warn!(
                        error = %e,
                        item_id = %item.id,
                        name = %item.name,
                        "lifecycle patch failed"
                    );
                    patch_failed_count += 1;
                } else {
                    tracing::trace!(item_id = %item.id, name = %item.name, "lifecycle patch applied");
                    patched_count += 1;
                }
            }
            None => {
                tracing::trace!(item_id = %item.id, name = %item.name, "lifecycle plugin produced no patch");
            }
        }
    }

    if patch_attempt_count > 0 {
        let outcome = if patch_failed_count == 0 {
            uptrakit_audit_log::AuditOutcome::Success
        } else if patched_count > 0 {
            uptrakit_audit_log::AuditOutcome::Partial
        } else {
            uptrakit_audit_log::AuditOutcome::Failed
        };
        emit_service_inventory_audit(
            state,
            service_model,
            uptrakit_audit_log::AuditActionType::SOFTWARE_ITEM_ENRICH,
            outcome,
            Some((
                "service",
                service_model.id.to_string(),
                Some(service_model.friendly_name.clone()),
            )),
            serde_json::json!({
                "examined_count": examined_count,
                "patch_attempt_count": patch_attempt_count,
                "patched_count": patched_count,
                "patch_failed_count": patch_failed_count,
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use parking_lot::Mutex;
    use tracing::field::{Field, Visit};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::SubscriberExt;

    use super::{DiscoveryOverrideConflict, handle_discovery_results, log_override_conflicts};

    #[derive(Default)]
    struct FieldCapture(HashMap<String, String>);

    impl Visit for FieldCapture {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }
    }

    /// One captured event: level plus its recorded fields.
    type CapturedEvent = (String, HashMap<String, String>);

    struct CaptureLayer(Arc<Mutex<Vec<CapturedEvent>>>);

    impl<S: tracing::Subscriber> Layer<S> for CaptureLayer {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut visitor = FieldCapture::default();
            event.record(&mut visitor);
            self.0
                .lock()
                .push((event.metadata().level().to_string(), visitor.0));
        }
    }

    fn conflict(key: &str) -> DiscoveryOverrideConflict {
        DiscoveryOverrideConflict {
            software_item_id: uuid::uuid!("0190a000-0000-7000-8000-00000000abcd"),
            software_item_name: "MyApp".to_string(),
            plugin_type: "releases.github".to_string(),
            role: "fetch_releases".to_string(),
            key: key.to_string(),
            proposed_value: format!("\"proposed-{key}\""),
            stored_value: format!("\"stored-{key}\""),
        }
    }

    #[test]
    fn logs_exactly_one_warn_per_conflict_with_key_proposed_and_stored() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(CaptureLayer(Arc::clone(&events)));
        let _guard = tracing::subscriber::set_default(subscriber);

        log_override_conflicts(&[conflict("tag_prefix"), conflict("asset_pattern")]);
        log_override_conflicts(&[]);

        let events = events.lock();
        assert_eq!(events.len(), 2, "one event per conflict, none for empty");
        for (event, key) in events.iter().zip(["tag_prefix", "asset_pattern"]) {
            assert_eq!(event.0, "WARN");
            assert_eq!(
                event.1.get("software_item_id").map(String::as_str),
                Some("0190a000-0000-7000-8000-00000000abcd")
            );
            assert_eq!(
                event.1.get("plugin_type").map(String::as_str),
                Some("releases.github")
            );
            assert_eq!(
                event.1.get("role").map(String::as_str),
                Some("fetch_releases")
            );
            assert_eq!(event.1.get("key").map(String::as_str), Some(key));
            assert_eq!(
                event.1.get("proposed").map(String::as_str),
                Some(format!("\"proposed-{key}\"").as_str())
            );
            assert_eq!(
                event.1.get("stored").map(String::as_str),
                Some(format!("\"stored-{key}\"").as_str())
            );
        }
    }

    /// The handler must forward the conflicts reported by
    /// `process_discovery_results` to the warn log (stored value wins).
    #[tokio::test]
    async fn handler_logs_override_conflict_from_second_discovery_pass() {
        use uptrakit_wire::report_tracker::ReportTracker;
        use uptrakit_wire::{
            DiscoveredSoftware, DiscoveryPluginResult, DiscoveryResultsPayload, DiscoveryTarget,
            PluginRole, plugin_ids,
        };

        use crate::test_harness::fixtures::{insert_host, insert_service, link_service_host};
        use crate::test_harness::{build_test_state, insert_default_tenant, setup_migrated_db};
        use uptrakit_shared_db::entity::service::ServiceStatus;

        let db = setup_migrated_db().await;
        let tenant_id = insert_default_tenant(&db).await;
        let (state, _jwt) = build_test_state(db.clone(), tenant_id).await;
        let svc = insert_service(&db, tenant_id, ServiceStatus::Approved).await;
        let host = insert_host(&db, tenant_id).await;
        link_service_host(&db, svc.id, host.id).await;
        let mut report_tracker = ReportTracker::new();

        let payload_with = |tag_prefix: &str| DiscoveryResultsPayload {
            host_machine_id: host.machine_id.clone(),
            results: vec![DiscoveryPluginResult {
                plugin_type: plugin_ids::DISCOVERY_PROXMOX_HELPER_SCRIPTS.clone(),
                plugin_config_id: None,
                error: None,
                discoveries: vec![DiscoveredSoftware {
                    package_identifier: "myapp".to_string(),
                    name: "MyApp".to_string(),
                    installed_version: "1.2.3".to_string(),
                    targets: vec![DiscoveryTarget {
                        plugin_type: plugin_ids::RELEASES_GITHUB.clone(),
                        plugin_config: serde_json::json!({}),
                        plugin_config_name: "GitHub Releases".to_string(),
                        roles: vec![PluginRole::FetchReleases],
                        package_identifier: Some("owner/repo".to_string()),
                        config_override: Some(serde_json::json!({"tag_prefix": tag_prefix})),
                        execution_site: None,
                    }],
                    extra: None,
                    featured: false,
                    qualifier: None,
                    plugin_package_identifier: None,
                    installed_display_version: None,
                }],
            }],
        };

        // Pass 1 seeds the stored override; no capture installed.
        handle_discovery_results(&state, svc.id, payload_with("v"), None, &mut report_tracker)
            .await;

        let events = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(CaptureLayer(Arc::clone(&events)));
        let _guard = tracing::subscriber::set_default(subscriber);
        handle_discovery_results(&state, svc.id, payload_with("w"), None, &mut report_tracker)
            .await;

        let events = events.lock();
        let conflict_events: Vec<_> = events
            .iter()
            .filter(|(level, fields)| {
                level == "WARN"
                    && fields
                        .get("message")
                        .is_some_and(|m| m.contains("override conflicts"))
            })
            .collect();
        assert_eq!(conflict_events.len(), 1, "one conflict warn: {events:?}");
        let fields = &conflict_events[0].1;
        assert_eq!(fields.get("key").map(String::as_str), Some("tag_prefix"));
        assert_eq!(fields.get("proposed").map(String::as_str), Some("\"w\""));
        assert_eq!(fields.get("stored").map(String::as_str), Some("\"v\""));
    }
}
