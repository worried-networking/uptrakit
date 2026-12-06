//! Database query helpers for the autodiscovery feature.
//!
//! Covers:
//! - Ignore rule management (create / list / delete)
//! - Auto-creation of default plugin configs from discovery targets
//! - Processing incoming `DiscoveryResults` payloads (creating pending software
//!   items and upserting host-software-item links)
//!
//! The controller is completely generic: plugins return structured
//! [`DiscoveryTarget`](uptrakit_shared_types::DiscoveryTarget) values that
//! specify exactly which plugin configs and roles to create -- no plugin-specific
//! synthesis logic lives here.

mod discovery_items;
mod ignore_rules;
mod reconcile;

pub mod default_configs;

// Re-export all public items so callers see the same API as before.
pub use default_configs::find_or_create_default_plugin_config;
pub use discovery_items::DiscoveryOverrideConflict;
pub use ignore_rules::{
    SoftwareIgnoreView, batch_delete_ignore_rules, create_or_ignore_ignore_rule,
    create_or_ignore_ignore_rule_in_tx, delete_ignore_rule, delete_ignore_rule_in_tx,
    list_ignore_rules,
};

use std::collections::HashSet;
use time::OffsetDateTime;
use uptrakit_shared_macros::impl_report_conversion;
use uptrakit_wire::{DiscoveryPluginResult, DiscoveryResultsPayload};
use uuid::Uuid;

/// Error returned by autodiscovery query helpers.
#[derive(Debug, thiserror::Error)]
pub enum AutodiscoveryError {
    #[error("database error: {0}")]
    Db(sea_orm::DbErr),
    #[error("audit log error: {0}")]
    Audit(uptrakit_audit_log::AuditLogError),
    #[error("config encryption failed: {0}")]
    Encryption(String),
}

pub type Result<T> = std::result::Result<T, rootcause::Report<AutodiscoveryError>>;
impl_report_conversion!(sea_orm::DbErr => AutodiscoveryError::Db);
impl_report_conversion!(uptrakit_audit_log::AuditLogError => AutodiscoveryError::Audit);

// -- Process discovery results --

/// Compute the effective `(package_identifier, qualifier)` set reported by a
/// single plugin result, ahead of any ignore-list filtering.
///
/// Reuses the same identifier-resolution rules `discovery_items` applies when
/// writing rows, so the set exactly mirrors what will end up assigned:
/// - Target-based items: mirrors the stored key exactly --
///   `host_software_item.package_identifier` ends up set to
///   `target_item.effective_plugin_pkg_id()`, i.e. the item's own
///   `plugin_package_identifier` (if set) takes precedence OVER the target's
///   `package_identifier` override, which in turn falls back to the item's own
///   `package_identifier` -- mirrors `discovery_items::process_targets_discovery`
///   composed with `DiscoveredItemInfo::effective_plugin_pkg_id()`.
/// - Plain items (no targets): `DiscoveredItemInfo::effective_plugin_pkg_id()`
///   (the `plugin_package_identifier` override, or `package_identifier`).
///
/// The qualifier is always the discovered item's own `qualifier` -- targets do
/// not override it. Qualifier-bearing links (e.g. Docker containers) reconcile
/// within their qualifier, so a snapshot reporting only qualifier "a" does not
/// affect a link keyed to qualifier "b" even when both share a
/// `package_identifier`.
fn effective_identifier_set(result: &DiscoveryPluginResult) -> HashSet<(String, Option<String>)> {
    let mut ids = HashSet::new();
    for item in &result.discoveries {
        if item.targets.is_empty() {
            let effective = item
                .plugin_package_identifier
                .as_deref()
                .unwrap_or(&item.package_identifier);
            ids.insert((effective.to_string(), item.qualifier.clone()));
        } else {
            for target in &item.targets {
                // Mirror the stored key exactly: host_software_item.package_identifier =
                // target_item.effective_plugin_pkg_id() = plugin_package_identifier (if set),
                // else the target's package_identifier override, else the item's own
                // package_identifier. Omitting the plugin_package_identifier layer makes
                // Docker links (plugin_package_identifier set, target package_identifier None)
                // read as absent every cycle -> false deactivation of installed software.
                let base = target
                    .package_identifier
                    .as_deref()
                    .unwrap_or(&item.package_identifier);
                let effective = item.plugin_package_identifier.as_deref().unwrap_or(base);
                ids.insert((effective.to_string(), item.qualifier.clone()));
            }
        }
    }
    ids
}

/// Process a `DiscoveryResultsPayload` received from an agent.
///
/// For each plugin result, delegates to one of two generic processing paths:
///
/// 1. **Target-based**: Items with non-empty `targets` are processed via
///    [`process_targets_discovery`] -- each target drives plugin-config
///    find-or-create and role-assignment creation.
/// 2. **Config-ID-based**: Items with empty `targets` use the pre-existing
///    `plugin_config_id` from the result for all three standard roles.
///
/// Returns override conflicts detected while upserting role assignments (the
/// stored values win); the caller decides how to surface them.
///
/// # Errors
///
/// Returns an [`AutodiscoveryError`] report when a database read or write
/// fails; conflicts collected before the failure are dropped.
#[tracing::instrument(skip_all, fields(%tenant_id, %host_id))]
pub async fn process_discovery_results(
    db: &sea_orm::DatabaseConnection,
    audit: &uptrakit_audit_log::AuditEmitter,
    agent_id: Uuid,
    tenant_id: Uuid,
    host_id: Uuid,
    ops: &dyn uptrakit_plugin_infrastructure_registry::PluginConfigOps,
    payload: DiscoveryResultsPayload,
) -> Result<Vec<DiscoveryOverrideConflict>> {
    let now = OffsetDateTime::now_utc();

    // Load the tenant-wide ignore set once for the entire discovery run.
    let ignore_set = discovery_items::load_ignore_set(db, tenant_id).await?;

    // Bundles `audit` + `ops` once for every write site reachable from the
    // per-target loop (see `DiscoveryDeps` for why).
    let deps = discovery_items::DiscoveryDeps::new(audit, ops);
    let mut conflicts = Vec::new();

    for result in payload.results {
        if let Some(ref err) = result.error {
            tracing::warn!(
                %agent_id,
                plugin_type = %result.plugin_type,
                error = %err,
                "discovery plugin reported an error, skipping"
            );
            continue;
        }

        // Built from the RAW result (pre-ignore-filter) so reconcile sees every
        // identifier the snapshot reported, regardless of the tenant-wide
        // ignore list.
        let ids = effective_identifier_set(&result);

        if !result.discoveries.is_empty() {
            conflicts.extend(
                discovery_items::process_plugin_result(
                    db,
                    &deps,
                    tenant_id,
                    host_id,
                    now,
                    &result,
                    &ignore_set,
                )
                .await?,
            );
        } else {
            tracing::debug!(
                %agent_id,
                plugin_type = %result.plugin_type,
                "discovery plugin returned no items"
            );
        }

        reconcile::reconcile_plugin_result(db, audit, tenant_id, host_id, now, &result, &ids)
            .await?;
    }

    Ok(conflicts)
}

// -- Shared test helpers --

#[expect(
    unreachable_pub,
    reason = "publicly visible for cross-module test access but not crate-public"
)]
#[cfg_attr(
    all(test, feature = "db-sqlite"),
    expect(
        clippy::expect_used,
        reason = "test helpers: panics on setup failure are acceptable"
    )
)]
#[cfg(all(test, feature = "db-sqlite"))]
pub(crate) mod tests_common {
    use std::sync::Arc;

    use sea_orm::{
        ActiveModelTrait, ConnectOptions, Database, DatabaseConnection, EntityTrait, Set,
    };
    use uptrakit_audit_log::{AuditEmitter, AuditLogDispatcher, NoopBackend};
    use uptrakit_plugin_infrastructure_registry::{
        CatalogConfig, InstancePluginStates, PluginCatalog, PluginConfigOps, PluginDescriptor,
        PluginMetadataOps, build_catalog,
    };
    use uptrakit_shared_db::entity::{
        host, host_software_item, host_software_item_plugin, plugin_config, prelude::*,
        software_item, tenant,
    };
    use uptrakit_shared_types::PluginTypeId;
    use uptrakit_wire::{
        DiscoveredSoftware as WireDiscoveredSoftware, DiscoveryPluginResult, DiscoveryTarget,
        PluginRole, plugin_ids,
    };
    use uuid::Uuid;

    /// No-op `PluginConfigOps` stub for tests that never set a target's
    /// `config_override` (i.e. every fixture in this module except the
    /// sensitive-stripping tests): `get()` always returns `None`, so the
    /// discovery config-override strip/fail-closed guard degrades to
    /// "drop wholesale" -- a no-op when the override was already `None`.
    pub struct NoopOps;

    impl PluginMetadataOps for NoopOps {
        fn get(&self, _id: &PluginTypeId) -> Option<&PluginDescriptor> {
            None
        }
        fn all(&self) -> Vec<&PluginDescriptor> {
            vec![]
        }
        fn instance_enabled(&self, _id: &PluginTypeId) -> bool {
            true
        }
    }
    impl PluginConfigOps for NoopOps {}

    /// Real, fully-populated plugin catalog (all compiled-in descriptors,
    /// every instance-scoped plugin disabled) for tests that need a live
    /// descriptor's actual sensitive-path metadata -- e.g. asserting that
    /// GitHub's `auth_token` is stripped from a discovery `config_override`.
    pub fn real_plugin_ops() -> PluginCatalog {
        build_catalog(
            &CatalogConfig::default(),
            InstancePluginStates::all_disabled(),
        )
        .expect("build production plugin catalog")
    }

    pub async fn setup_db() -> DatabaseConnection {
        // Tests never initialize a real master key; plaintext mode lets the
        // encrypted `plugin_configs.config` column round-trip without one --
        // both the fixture helper below and the production paths under test
        // (`find_or_create_default_plugin_config`, `process_plugin_result`)
        // encrypt. Safe to call repeatedly, and it must live here so every
        // test reaches it under a process-per-test runner.
        uptrakit_crypto::enable_plaintext_mode();
        let opt = ConnectOptions::new("sqlite::memory:");
        let db = Database::connect(opt).await.expect("test db");
        uptrakit_shared_db::migration::run_migrations(&db)
            .await
            .expect("migrations");
        db
    }

    /// Shared no-op `AuditEmitter` for `process_discovery_results` test callers.
    ///
    /// Backed only by a `NoopBackend`-wrapped dispatcher, so `emit_event`/
    /// `emit_stateful` calls are inert -- reconciliation tests (4c) share this
    /// so they don't each need to construct their own emitter.
    pub fn test_emitter() -> AuditEmitter {
        AuditEmitter::new(AuditLogDispatcher::new(Arc::new(NoopBackend)))
    }

    // -- FK-setup helpers --

    pub async fn insert_tenant(db: &DatabaseConnection, id: Uuid) {
        let now = time::OffsetDateTime::now_utc();
        tenant::ActiveModel {
            id: Set(id),
            name: Set("Test Tenant".to_string()),
            slug: Set(id.to_string()),
            is_default: Set(false),
            created_at: Set(now),
            updated_at: Set(now),
            deactivated_at: Set(None),
        }
        .insert(db)
        .await
        .expect("insert tenant");
    }

    pub async fn insert_host(db: &DatabaseConnection, id: Uuid, tenant_id: Uuid) {
        let now = time::OffsetDateTime::now_utc();
        host::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            machine_id: Set(id.to_string()),
            hostname: Set("test-host".to_string()),
            friendly_name: Set("Test Host".to_string()),
            os_type: Set(None),
            os_version: Set(None),
            architecture: Set(None),
            ip_address: Set(None),
            host_features: Set(None),
            last_seen_at: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            deactivated_at: Set(None),
        }
        .insert(db)
        .await
        .expect("insert host");
    }

    pub async fn insert_plugin_config(db: &DatabaseConnection, id: Uuid, tenant_id: Uuid) {
        let now = time::OffsetDateTime::now_utc();
        plugin_config::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            name: Set(format!("Test Plugin Config {id}")),
            plugin_type: Set("package-manager.homebrew".to_string()),
            config: Set(
                uptrakit_shared_db::encrypted_columns::EncryptedPluginConfig::from_json(
                    &serde_json::json!({}),
                )
                .expect("encrypt test config"),
            ),
            enabled: Set(true),
            created_at: Set(now),
            updated_at: Set(now),
            deactivated_at: Set(None),
            credential_updated_at: Set(None),
        }
        .insert(db)
        .await
        .expect("insert plugin_config");
    }

    // -- query helpers --

    pub async fn insert_software_item(
        db: &DatabaseConnection,
        id: Uuid,
        tenant_id: Uuid,
        name: &str,
        deactivated_at: Option<time::OffsetDateTime>,
    ) {
        let now = time::OffsetDateTime::now_utc();
        let model = software_item::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            name: Set(name.to_string()),
            featured: Set(false),
            icon_url: Set(None),
            last_checked_at: Set(None),
            awaiting_restart_timeout: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            deactivated_at: Set(deactivated_at),
        };
        SoftwareItem::insert(model)
            .exec(db)
            .await
            .expect("insert software_item");
    }

    pub async fn insert_host_link(
        db: &DatabaseConnection,
        host_id: Uuid,
        software_item_id: Uuid,
        plugin_config_id: Uuid,
        package_identifier: &str,
    ) {
        let now = time::OffsetDateTime::now_utc();
        let hsi_id = Uuid::now_v7();
        let link = host_software_item::ActiveModel {
            id: Set(hsi_id),
            host_id: Set(host_id),
            software_item_id: Set(software_item_id),
            qualifier: Set(None),
            plugin_config_id: Set(Some(plugin_config_id)),
            package_identifier: Set(Some(package_identifier.to_string())),
            installed_version: Set(Some("1.0.0".to_string())),
            installed_version_detected_at: Set(Some(now)),
            installed_display_version: Set(None),
            latest_version: Set(None),
            latest_version_fetched_at: Set(None),
            latest_release_metadata: Set(None),
            last_updated_at: Set(None),
            linked_at: Set(now),
            update_category: Set("unknown".to_string()),
            deactivated_at: Set(None),
            last_discovered_at: Set(None),
            discovery_source: Set(None),
            missing_since: Set(None),
        };
        HostSoftwareItem::insert(link)
            .exec(db)
            .await
            .expect("insert host_software_item");

        // Also create plugin link rows for all three roles to match the new schema.
        for role in ["detect_version", "fetch_releases", "execute_update"] {
            let plugin_link = host_software_item_plugin::ActiveModel {
                id: Set(Uuid::now_v7()),
                host_id: Set(host_id),
                software_item_id: Set(software_item_id),
                host_software_item_id: Set(hsi_id),
                plugin_config_id: Set(Some(plugin_config_id)),
                plugin_type: Set("package-manager.homebrew".to_string()),
                role: Set(role.to_string()),
                ordinal: Set(0),
                package_identifier: Set(package_identifier.to_string()),
                config: Set(None),
                execution_site: Set("auto".to_string()),
                created_at: Set(now),
                updated_at: Set(now),
            };
            HostSoftwareItemPlugin::insert(plugin_link)
                .exec(db)
                .await
                .expect("insert host_software_item_plugin");
        }
    }

    /// Like [`insert_host_link`] but sets discovery provenance columns
    /// (`discovery_source`, `last_discovered_at`, `missing_since`) and an
    /// optional `qualifier`, so reconciliation's candidate filter picks the
    /// row up. Returns the inserted link id.
    #[expect(
        clippy::too_many_arguments,
        reason = "test helper: explicit over builder for a fixed, well-understood set of reconciliation setup fields"
    )]
    pub async fn insert_discovered_host_link(
        db: &DatabaseConnection,
        host_id: Uuid,
        software_item_id: Uuid,
        plugin_config_id: Uuid,
        package_identifier: &str,
        qualifier: Option<&str>,
        discovery_source: &str,
        last_discovered_at: Option<time::OffsetDateTime>,
        missing_since: Option<time::OffsetDateTime>,
        deactivated_at: Option<time::OffsetDateTime>,
    ) -> Uuid {
        let now = time::OffsetDateTime::now_utc();
        let hsi_id = Uuid::now_v7();
        let link = host_software_item::ActiveModel {
            id: Set(hsi_id),
            host_id: Set(host_id),
            software_item_id: Set(software_item_id),
            qualifier: Set(qualifier.map(str::to_string)),
            plugin_config_id: Set(Some(plugin_config_id)),
            package_identifier: Set(Some(package_identifier.to_string())),
            installed_version: Set(Some("1.0.0".to_string())),
            installed_version_detected_at: Set(Some(now)),
            installed_display_version: Set(None),
            latest_version: Set(None),
            latest_version_fetched_at: Set(None),
            latest_release_metadata: Set(None),
            last_updated_at: Set(None),
            linked_at: Set(now),
            update_category: Set("unknown".to_string()),
            deactivated_at: Set(deactivated_at),
            last_discovered_at: Set(last_discovered_at),
            discovery_source: Set(Some(discovery_source.to_string())),
            missing_since: Set(missing_since),
        };
        HostSoftwareItem::insert(link)
            .exec(db)
            .await
            .expect("insert host_software_item");
        hsi_id
    }

    // -- Helper: make DiscoveryPluginResult with targets --

    pub fn all_roles() -> Vec<PluginRole> {
        vec![
            PluginRole::DetectVersion,
            PluginRole::FetchReleases,
            PluginRole::ExecuteUpdate,
        ]
    }

    pub fn phs_result_with_github_target(
        pkg_id: &str,
        name: &str,
        version: &str,
        owner: &str,
        repo: &str,
    ) -> DiscoveryPluginResult {
        DiscoveryPluginResult {
            plugin_type: plugin_ids::DISCOVERY_PROXMOX_HELPER_SCRIPTS.clone(),
            plugin_config_id: None,
            error: None,
            discoveries: vec![WireDiscoveredSoftware {
                package_identifier: pkg_id.to_string(),
                name: name.to_string(),
                installed_version: version.to_string(),
                targets: vec![DiscoveryTarget {
                    plugin_type: plugin_ids::RELEASES_GITHUB.clone(),
                    plugin_config: serde_json::json!({
                        "owner": owner,
                        "repo": repo,
                        "tag_strip_prefix": "v",
                        "include_prereleases": false,
                        "asset_patterns": [],
                        "detect_installed_version_command":
                            r#"cat -- "${HOME}/.{package_identifier}""#,
                        "install_command": "env PHS_SILENT=1 /usr/bin/update",
                    }),
                    plugin_config_name: format!("{owner}/{repo}"),
                    roles: all_roles(),
                    package_identifier: None,
                    config_override: None,
                    execution_site: None,
                }],
                extra: None,
                featured: false,
                qualifier: None,
                plugin_package_identifier: None,
                installed_display_version: None,
            }],
        }
    }

    pub fn phs_result_with_apt_target(
        pkg_id: &str,
        name: &str,
        version: &str,
    ) -> DiscoveryPluginResult {
        DiscoveryPluginResult {
            plugin_type: plugin_ids::DISCOVERY_PROXMOX_HELPER_SCRIPTS.clone(),
            plugin_config_id: None,
            error: None,
            discoveries: vec![WireDiscoveredSoftware {
                package_identifier: pkg_id.to_string(),
                name: name.to_string(),
                installed_version: version.to_string(),
                targets: vec![DiscoveryTarget {
                    plugin_type: plugin_ids::PACKAGE_MANAGER_APT.clone(),
                    plugin_config: serde_json::json!({}),
                    plugin_config_name: "APT (auto)".to_string(),
                    roles: all_roles(),
                    package_identifier: None,
                    config_override: None,
                    execution_site: None,
                }],
                extra: None,
                featured: false,
                qualifier: None,
                plugin_package_identifier: None,
                installed_display_version: None,
            }],
        }
    }

    pub fn phs_result_no_targets(pkg_id: &str) -> DiscoveryPluginResult {
        DiscoveryPluginResult {
            plugin_type: plugin_ids::DISCOVERY_PROXMOX_HELPER_SCRIPTS.clone(),
            plugin_config_id: None,
            error: None,
            discoveries: vec![WireDiscoveredSoftware {
                package_identifier: pkg_id.to_string(),
                name: pkg_id.to_string(),
                installed_version: "1.0.0".to_string(),
                targets: vec![],
                extra: None,
                featured: false,
                qualifier: None,
                plugin_package_identifier: None,
                installed_display_version: None,
            }],
        }
    }

    /// Mirrors the *actual* PHS plugin output for a GitHub-managed LXC container:
    /// - Target 1: `ReleasesGithub`, `FetchReleases` only,
    ///   `package_identifier = Some("owner/repo")`
    /// - Target 2: `GenericShell`, `[DetectVersion, ExecuteUpdate]`,
    ///   `package_identifier = None` (falls back to `pkg_id`)
    pub fn phs_result_with_two_targets(
        pkg_id: &str,
        name: &str,
        version: &str,
        owner: &str,
        repo: &str,
    ) -> DiscoveryPluginResult {
        DiscoveryPluginResult {
            plugin_type: plugin_ids::DISCOVERY_PROXMOX_HELPER_SCRIPTS.clone(),
            plugin_config_id: None,
            error: None,
            discoveries: vec![WireDiscoveredSoftware {
                package_identifier: pkg_id.to_string(),
                name: name.to_string(),
                installed_version: version.to_string(),
                targets: vec![
                    DiscoveryTarget {
                        plugin_type: plugin_ids::RELEASES_GITHUB.clone(),
                        plugin_config: serde_json::json!({
                            "tag_strip_prefix": "v",
                            "include_prereleases": false,
                            "asset_patterns": [],
                        }),
                        plugin_config_name: "GitHub Releases".to_string(),
                        roles: vec![PluginRole::FetchReleases],
                        package_identifier: Some(format!("{owner}/{repo}")),
                        config_override: None,
                        execution_site: None,
                    },
                    DiscoveryTarget {
                        plugin_type: plugin_ids::GENERIC_SHELL.clone(),
                        plugin_config: serde_json::json!({
                            "version_command": "phs-app --version",
                            "update_command": "phs-update",
                        }),
                        plugin_config_name: "PHS Shell".to_string(),
                        roles: vec![PluginRole::DetectVersion, PluginRole::ExecuteUpdate],
                        package_identifier: None,
                        config_override: None,
                        execution_site: None,
                    },
                ],
                extra: None,
                featured: false,
                qualifier: None,
                plugin_package_identifier: None,
                installed_display_version: None,
            }],
        }
    }

    /// [`phs_result_with_two_targets`] with per-target `config_override`s,
    /// for the fill-if-NULL / conflict-detection tests.
    pub fn phs_result_with_two_targets_and_overrides(
        pkg_id: &str,
        name: &str,
        version: &str,
        owner: &str,
        repo: &str,
        fetch_override: Option<serde_json::Value>,
        shell_override: Option<serde_json::Value>,
    ) -> DiscoveryPluginResult {
        let mut result = phs_result_with_two_targets(pkg_id, name, version, owner, repo);
        // The base helper always emits one item with the github target
        // first and the shell target second.
        if let Some(discovery) = result.discoveries.first_mut() {
            let mut targets = discovery.targets.iter_mut();
            if let Some(fetch_target) = targets.next() {
                fetch_target.config_override = fetch_override;
            }
            if let Some(shell_target) = targets.next() {
                shell_target.config_override = shell_override;
            }
        }
        result
    }
}

#[cfg(all(test, feature = "db-sqlite"))]
mod tests {
    use super::*;
    use tests_common::*;
    use uptrakit_shared_db::entity::{
        host_software_item, host_software_item_plugin, plugin_config, prelude::*,
    };
    use uptrakit_wire::plugin_ids;

    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, Set};

    /// `effective_identifier_set` must key on `(effective_package_identifier, qualifier)`,
    /// reusing the same resolution rules as `discovery_items`:
    /// - target-based items: `item.plugin_package_identifier.unwrap_or(target.package_identifier.unwrap_or(item.package_identifier))`
    /// - plain items (no targets): `item.effective_plugin_pkg_id()`
    ///
    /// A target's `package_identifier` override must replace the raw discovery-level id
    /// in the set (not add alongside it), and a plain item's qualifier must be preserved
    /// as part of the key so qualifier-bearing links reconcile independently.
    #[tokio::test]
    async fn effective_identifier_set_uses_target_override_and_qualifier() {
        let result = uptrakit_wire::DiscoveryPluginResult {
            plugin_type: plugin_ids::DISCOVERY_PROXMOX_HELPER_SCRIPTS.clone(),
            plugin_config_id: None,
            error: None,
            discoveries: vec![
                // Target-based item: the target overrides package_identifier.
                uptrakit_wire::DiscoveredSoftware {
                    package_identifier: "raw-discovery-id".to_string(),
                    name: "BookLore".to_string(),
                    installed_version: "1.18.5".to_string(),
                    targets: vec![uptrakit_wire::DiscoveryTarget {
                        plugin_type: plugin_ids::RELEASES_GITHUB.clone(),
                        plugin_config: serde_json::json!({}),
                        plugin_config_name: "BookLore/BookLore".to_string(),
                        roles: all_roles(),
                        package_identifier: Some("BookLore/BookLore".to_string()),
                        config_override: None,
                        execution_site: None,
                    }],
                    extra: None,
                    featured: false,
                    qualifier: None,
                    plugin_package_identifier: None,
                    installed_display_version: None,
                },
                // Plain item (no targets) carrying a qualifier (e.g. Docker container).
                uptrakit_wire::DiscoveredSoftware {
                    package_identifier: "nginx:latest".to_string(),
                    name: "nginx".to_string(),
                    installed_version: "1.24.0".to_string(),
                    targets: vec![],
                    extra: None,
                    featured: false,
                    qualifier: Some("web-server".to_string()),
                    plugin_package_identifier: None,
                    installed_display_version: None,
                },
            ],
        };

        let ids = effective_identifier_set(&result);

        assert!(
            ids.contains(&("BookLore/BookLore".to_string(), None)),
            "expected the target's package_identifier override in the set"
        );
        assert!(
            !ids.contains(&("raw-discovery-id".to_string(), None)),
            "raw discovery-level id must NOT appear once a target overrides it"
        );
        assert!(
            ids.contains(&("nginx:latest".to_string(), Some("web-server".to_string()))),
            "expected the plain item's effective_plugin_pkg_id() paired with its qualifier"
        );
        assert_eq!(ids.len(), 2, "expected exactly two identifier-set entries");
    }

    /// Regression test for a false-deactivation bug: Docker discovery emits a
    /// target-based item (non-empty `targets`, target `package_identifier: None`)
    /// that also carries `plugin_package_identifier: Some(..)`. The write path
    /// (`discovery_items::process_targets_discovery` + `find_or_create_software_item`)
    /// stores `host_software_item.package_identifier` as
    /// `target_item.effective_plugin_pkg_id()`, which prefers
    /// `plugin_package_identifier` over the target's `package_identifier`
    /// override. `effective_identifier_set` must mirror that same precedence so
    /// the stored key is recognized as present on every reconciliation pass,
    /// instead of reading as absent and eventually deactivating a still-installed
    /// container.
    #[tokio::test]
    async fn effective_identifier_set_docker_link_stays_present() {
        let result = uptrakit_wire::DiscoveryPluginResult {
            plugin_type: plugin_ids::RELEASES_DOCKER.clone(),
            plugin_config_id: None,
            error: None,
            discoveries: vec![uptrakit_wire::DiscoveredSoftware {
                package_identifier: "nginx:latest".to_string(),
                name: "nginx".to_string(),
                installed_version: "sha256:deadbeef".to_string(),
                targets: vec![uptrakit_wire::DiscoveryTarget {
                    plugin_type: plugin_ids::RELEASES_DOCKER.clone(),
                    plugin_config: serde_json::json!({}),
                    plugin_config_name: "Docker".to_string(),
                    roles: all_roles(),
                    package_identifier: None,
                    config_override: None,
                    execution_site: None,
                }],
                extra: Some(serde_json::json!({ "container": "web-server" })),
                featured: true,
                qualifier: Some("web-server".to_string()),
                plugin_package_identifier: Some("nginx:latest#web-server".to_string()),
                installed_display_version: None,
            }],
        };

        let ids = effective_identifier_set(&result);

        assert!(
            ids.contains(&(
                "nginx:latest#web-server".to_string(),
                Some("web-server".to_string())
            )),
            "expected plugin_package_identifier to take precedence over the target's \
             None package_identifier override, matching the stored host_software_item key"
        );
        assert!(
            !ids.contains(&("nginx:latest".to_string(), Some("web-server".to_string()))),
            "the bare package_identifier (dropping plugin_package_identifier) must NOT \
             appear -- that shape is what caused every Docker container to read as absent"
        );
        assert_eq!(ids.len(), 1, "expected exactly one identifier-set entry");
    }

    /// When an item arrives with `plugin_config_id: None` but carries a
    /// `DiscoveryTarget`, the server must auto-create the plugin config and
    /// create a `host_software_items` link row.
    ///
    /// This covers the first-run Homebrew / APT discovery path where no plugin
    /// config exists for the tenant yet.
    #[tokio::test]
    async fn target_based_auto_creates_config_and_host_link() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;

        let payload = uptrakit_wire::DiscoveryResultsPayload {
            host_machine_id: "test-machine".to_string(),
            results: vec![uptrakit_wire::DiscoveryPluginResult {
                plugin_type: plugin_ids::PACKAGE_MANAGER_HOMEBREW.clone(),
                plugin_config_id: None,
                error: None,
                discoveries: vec![uptrakit_wire::DiscoveredSoftware {
                    package_identifier: "wget".to_string(),
                    name: "wget".to_string(),
                    installed_version: "1.24.4".to_string(),
                    targets: vec![uptrakit_wire::DiscoveryTarget {
                        plugin_type: plugin_ids::PACKAGE_MANAGER_HOMEBREW.clone(),
                        plugin_config: serde_json::json!({"package_type": "formula"}),
                        plugin_config_name: "Homebrew (Formulae)".to_string(),
                        roles: all_roles(),
                        package_identifier: None,
                        config_override: None,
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

        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &NoopOps,
            payload,
        )
        .await
        .expect("process must succeed");

        // No plugin_config should be created for package manager types.
        let configs = PluginConfig::find()
            .filter(plugin_config::Column::TenantId.eq(tenant_id))
            .filter(plugin_config::Column::PluginType.eq("package-manager.homebrew"))
            .all(&db)
            .await
            .expect("query plugin configs");
        assert!(
            configs.is_empty(),
            "package managers no longer create plugin_configs"
        );

        // host_software_items link must have been created.
        let hsi_links = HostSoftwareItem::find()
            .filter(host_software_item::Column::HostId.eq(host_id))
            .all(&db)
            .await
            .expect("query host software items");
        assert_eq!(
            hsi_links.len(),
            1,
            "exactly one host_software_items row must exist"
        );
        assert_eq!(
            hsi_links[0].installed_version.as_deref(),
            Some("1.24.4"),
            "installed version must be recorded"
        );
    }

    /// Repeated discoveries with the same target are idempotent:
    /// the plugin config is reused and the first-run version is preserved.
    #[tokio::test]
    async fn target_based_idempotent_on_second_run() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;

        let make_payload = |version: &str| {
            let version = version.to_string();
            uptrakit_wire::DiscoveryResultsPayload {
                host_machine_id: "test-machine".to_string(),
                results: vec![uptrakit_wire::DiscoveryPluginResult {
                    plugin_type: plugin_ids::PACKAGE_MANAGER_HOMEBREW.clone(),
                    plugin_config_id: None,
                    error: None,
                    discoveries: vec![uptrakit_wire::DiscoveredSoftware {
                        package_identifier: "wget".to_string(),
                        name: "wget".to_string(),
                        installed_version: version,
                        targets: vec![uptrakit_wire::DiscoveryTarget {
                            plugin_type: plugin_ids::PACKAGE_MANAGER_HOMEBREW.clone(),
                            plugin_config: serde_json::json!({"package_type": "formula"}),
                            plugin_config_name: "Homebrew (Formulae)".to_string(),
                            roles: all_roles(),
                            package_identifier: None,
                            config_override: None,
                            execution_site: None,
                        }],
                        extra: None,
                        featured: false,
                        qualifier: None,
                        plugin_package_identifier: None,
                        installed_display_version: None,
                    }],
                }],
            }
        };

        // First run.
        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &NoopOps,
            make_payload("1.24.4"),
        )
        .await
        .expect("first run");

        // Second run with an updated version.
        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &NoopOps,
            make_payload("1.24.5"),
        )
        .await
        .expect("second run");

        // No plugin_config should be created for package manager types.
        let config_count = PluginConfig::find()
            .filter(plugin_config::Column::TenantId.eq(tenant_id))
            .filter(plugin_config::Column::PluginType.eq("package-manager.homebrew"))
            .count(&db)
            .await
            .expect("count configs");
        assert_eq!(
            config_count, 0,
            "package managers no longer create plugin_configs"
        );

        // Still exactly one host_software_items link, with the first-run version preserved.
        let hsi_links = HostSoftwareItem::find()
            .filter(host_software_item::Column::HostId.eq(host_id))
            .all(&db)
            .await
            .expect("query host software items");
        assert_eq!(
            hsi_links.len(),
            1,
            "must not create duplicate host_software_items rows"
        );
        assert_eq!(
            hsi_links[0].installed_version.as_deref(),
            Some("1.24.4"),
            "the first-run version must be preserved on the second run"
        );
    }

    /// Re-discovery must fill NULL `host_software_item_plugins.config` on
    /// every existing role row (including shell ExecuteUpdate) without
    /// touching a non-NULL `installed_version` (ADR-0037), and report zero
    /// conflicts.
    #[tokio::test]
    async fn rediscovery_fills_null_config_on_all_role_rows() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;
        let ops = real_plugin_ops();

        // Pass 1: targets without overrides -> role rows with NULL config.
        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets(
                "myapp", "MyApp", "1.2.3", "owner", "repo",
            )],
        };
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 1 must succeed");
        assert!(conflicts.is_empty());
        let links = HostSoftwareItemPlugin::find()
            .all(&db)
            .await
            .expect("load links");
        assert_eq!(links.len(), 3);
        assert!(links.iter().all(|l| l.config.is_none()));

        // Simulate a later version-check write that re-discovery must not
        // clobber (ADR-0037).
        let hsi = HostSoftwareItem::find()
            .one(&db)
            .await
            .expect("query hsi")
            .expect("hsi row must exist");
        let mut active: host_software_item::ActiveModel = hsi.into();
        active.installed_version = Set(Some("9.9.9".to_string()));
        active.update(&db).await.expect("update hsi");

        // Pass 2: same targets, now carrying per-target overrides.
        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                Some(serde_json::json!({"tag_prefix": "myapp-v"})),
                Some(serde_json::json!({"version_strip_prefix": "myapp-v"})),
            )],
        };
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 2 must succeed");
        assert!(conflicts.is_empty(), "fill path must not report conflicts");

        let links = HostSoftwareItemPlugin::find()
            .all(&db)
            .await
            .expect("reload links");
        assert_eq!(links.len(), 3, "no duplicate role rows");
        for link in &links {
            match link.plugin_type.as_str() {
                "releases.github" => assert_eq!(
                    link.config,
                    Some(serde_json::json!({"tag_prefix": "myapp-v"}))
                ),
                "generic.shell" => assert_eq!(
                    link.config,
                    Some(serde_json::json!({"version_strip_prefix": "myapp-v"}))
                ),
                other => panic!("unexpected plugin type {other}"),
            }
        }
        let hsi = HostSoftwareItem::find()
            .one(&db)
            .await
            .expect("query hsi")
            .expect("hsi row must exist");
        assert_eq!(
            hsi.installed_version.as_deref(),
            Some("9.9.9"),
            "re-discovery must preserve a non-NULL installed_version (ADR-0037)"
        );
    }

    /// A stored override never gets overwritten: the differing key surfaces
    /// as a conflict (stored value wins) while a still-NULL sibling row
    /// fills normally in the same pass.
    #[tokio::test]
    async fn rediscovery_reports_conflicts_and_keeps_stored_override() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;
        let ops = real_plugin_ops();

        // Pass 1: only the github fetch target carries an override.
        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                Some(serde_json::json!({"tag_prefix": "manual-v"})),
                None,
            )],
        };
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 1 must succeed");
        assert!(conflicts.is_empty());

        // Pass 2: differing github value + a fresh shell override.
        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                Some(serde_json::json!({"tag_prefix": "auto-v"})),
                Some(serde_json::json!({"version_strip_prefix": "auto-v"})),
            )],
        };
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 2 must succeed");
        assert_eq!(conflicts.len(), 1);
        let c = &conflicts[0];
        let item = SoftwareItem::find()
            .one(&db)
            .await
            .expect("query software item")
            .expect("software item must exist");
        assert_eq!(c.software_item_id, item.id);
        assert_eq!(c.software_item_name, "MyApp");
        assert_eq!(c.plugin_type, "releases.github");
        assert_eq!(c.role, "fetch_releases");
        assert_eq!(c.key, "tag_prefix");
        assert_eq!(c.proposed_value, "\"auto-v\"");
        assert_eq!(c.stored_value, "\"manual-v\"");

        let links = HostSoftwareItemPlugin::find()
            .all(&db)
            .await
            .expect("reload links");
        assert_eq!(links.len(), 3);
        for link in &links {
            match link.plugin_type.as_str() {
                "releases.github" => assert_eq!(
                    link.config,
                    Some(serde_json::json!({"tag_prefix": "manual-v"})),
                    "stored override must win"
                ),
                "generic.shell" => assert_eq!(
                    link.config,
                    Some(serde_json::json!({"version_strip_prefix": "auto-v"}))
                ),
                other => panic!("unexpected plugin type {other}"),
            }
        }
    }

    /// On a link this host already tracks, a role row the operator deleted
    /// stays deleted: re-discovery fills the surviving rows, never re-inserts
    /// the missing one, and reports no conflict (spec §4 case c).
    #[tokio::test]
    async fn rediscovery_never_recreates_deleted_role_row() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;
        let ops = real_plugin_ops();

        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets(
                "myapp", "MyApp", "1.2.3", "owner", "repo",
            )],
        };
        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 1 must succeed");

        // The operator removes the shell ExecuteUpdate assignment.
        let execute_row = HostSoftwareItemPlugin::find()
            .filter(host_software_item_plugin::Column::Role.eq("execute_update"))
            .one(&db)
            .await
            .expect("query execute row")
            .expect("execute row must exist");
        HostSoftwareItemPlugin::delete_by_id(execute_row.id)
            .exec(&db)
            .await
            .expect("delete execute row");

        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                Some(serde_json::json!({"tag_prefix": "myapp-v"})),
                Some(serde_json::json!({"version_strip_prefix": "myapp-v"})),
            )],
        };
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 2 must succeed");
        assert!(conflicts.is_empty(), "a deleted role row is not a conflict");

        let links = HostSoftwareItemPlugin::find()
            .all(&db)
            .await
            .expect("reload links");
        assert_eq!(
            links.len(),
            2,
            "re-discovery must not re-insert the deleted role row"
        );
        for link in &links {
            match link.role.as_str() {
                "fetch_releases" => assert_eq!(
                    link.config,
                    Some(serde_json::json!({"tag_prefix": "myapp-v"}))
                ),
                "detect_version" => assert_eq!(
                    link.config,
                    Some(serde_json::json!({"version_strip_prefix": "myapp-v"}))
                ),
                other => panic!("unexpected role {other}"),
            }
        }
    }

    /// Fill and conflict detection key on the link (`host_software_item_id`),
    /// never on role and plugin type alone: a second host tracking the same
    /// software item keeps its own role-row configs, and its stored value
    /// never reads as a conflict for the first host.
    #[tokio::test]
    async fn fill_and_conflict_stay_scoped_to_their_link() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_a = Uuid::now_v7();
        let host_b = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_a, tenant_id).await;
        insert_host(&db, host_b, tenant_id).await;
        let ops = real_plugin_ops();

        let run =
            |host_id: Uuid, fetch: Option<serde_json::Value>, shell: Option<serde_json::Value>| {
                let db = &db;
                let ops = &ops;
                async move {
                    let payload = DiscoveryResultsPayload {
                        host_machine_id: host_id.to_string(),
                        results: vec![phs_result_with_two_targets_and_overrides(
                            "myapp", "MyApp", "1.2.3", "owner", "repo", fetch, shell,
                        )],
                    };
                    process_discovery_results(
                        db,
                        &test_emitter(),
                        agent_id,
                        tenant_id,
                        host_id,
                        ops,
                        payload,
                    )
                    .await
                    .expect("discovery pass must succeed")
                }
            };

        // Host B first, so its rows precede host A's rows in the table.
        // Host B: fetch row stores "b-v", both shell rows stay NULL.
        run(host_b, Some(serde_json::json!({"tag_prefix": "b-v"})), None).await;
        // Host A: every role row NULL.
        run(host_a, None, None).await;

        // Host A fills its own NULL rows only.
        let conflicts = run(
            host_a,
            Some(serde_json::json!({"tag_prefix": "a-v"})),
            Some(serde_json::json!({"version_strip_prefix": "a-v"})),
        )
        .await;
        assert!(conflicts.is_empty(), "fill pass: {conflicts:?}");

        // Same proposal again: host A's rows hold equal values, so there is
        // no conflict, whatever host B stores.
        let conflicts = run(
            host_a,
            Some(serde_json::json!({"tag_prefix": "a-v"})),
            Some(serde_json::json!({"version_strip_prefix": "a-v"})),
        )
        .await;
        assert!(conflicts.is_empty(), "no-op pass: {conflicts:?}");

        let rows_of = |host_id: Uuid| {
            HostSoftwareItemPlugin::find()
                .filter(host_software_item_plugin::Column::HostId.eq(host_id))
                .all(&db)
        };
        let a_rows = rows_of(host_a).await.expect("load host A rows");
        assert_eq!(a_rows.len(), 3);
        for row in &a_rows {
            let expected = if row.role == "fetch_releases" {
                serde_json::json!({"tag_prefix": "a-v"})
            } else {
                serde_json::json!({"version_strip_prefix": "a-v"})
            };
            assert_eq!(row.config, Some(expected), "host A role {}", row.role);
        }
        let b_rows = rows_of(host_b).await.expect("load host B rows");
        assert_eq!(b_rows.len(), 3);
        for row in &b_rows {
            let expected =
                (row.role == "fetch_releases").then(|| serde_json::json!({"tag_prefix": "b-v"}));
            assert_eq!(row.config, expected, "host B role {}", row.role);
        }
    }

    /// The fill targets the discovery-owned `ordinal = 0` row only: an
    /// operator-added `ordinal = 1` row with the same role and plugin type
    /// keeps its NULL config.
    #[tokio::test]
    async fn fill_leaves_higher_ordinal_role_row_untouched() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;
        let ops = real_plugin_ops();

        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets(
                "myapp", "MyApp", "1.2.3", "owner", "repo",
            )],
        };
        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 1 must succeed");

        let fetch_row = HostSoftwareItemPlugin::find()
            .filter(host_software_item_plugin::Column::Role.eq("fetch_releases"))
            .one(&db)
            .await
            .expect("query fetch row")
            .expect("fetch row must exist");
        let extra_id = Uuid::now_v7();
        host_software_item_plugin::ActiveModel {
            id: Set(extra_id),
            host_id: Set(fetch_row.host_id),
            software_item_id: Set(fetch_row.software_item_id),
            host_software_item_id: Set(fetch_row.host_software_item_id),
            plugin_config_id: Set(fetch_row.plugin_config_id),
            plugin_type: Set(fetch_row.plugin_type.clone()),
            role: Set(fetch_row.role.clone()),
            ordinal: Set(1),
            package_identifier: Set(fetch_row.package_identifier.clone()),
            config: Set(None),
            execution_site: Set(fetch_row.execution_site.clone()),
            created_at: Set(fetch_row.created_at),
            updated_at: Set(fetch_row.updated_at),
        }
        .insert(&db)
        .await
        .expect("insert ordinal 1 row");

        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                Some(serde_json::json!({"tag_prefix": "fill-v"})),
                None,
            )],
        };
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 2 must succeed");
        assert!(conflicts.is_empty(), "{conflicts:?}");

        let filled = HostSoftwareItemPlugin::find_by_id(fetch_row.id)
            .one(&db)
            .await
            .expect("reload ordinal 0 row")
            .expect("ordinal 0 row must exist");
        assert_eq!(
            filled.config,
            Some(serde_json::json!({"tag_prefix": "fill-v"}))
        );
        let extra = HostSoftwareItemPlugin::find_by_id(extra_id)
            .one(&db)
            .await
            .expect("reload ordinal 1 row")
            .expect("ordinal 1 row must exist");
        assert_eq!(extra.config, None, "ordinal 1 row must stay NULL");
    }

    /// A second, qualified link of the same software item on the same host
    /// shares `(host_id, software_item_id)` with the discovered link. The fill
    /// and the conflict read key on `host_software_item_id` (spec section 4),
    /// so the discovered link never fills or compares the sibling's role rows.
    #[tokio::test]
    async fn fill_and_conflict_stay_scoped_to_their_qualifier_link() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;
        let ops = real_plugin_ops();

        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets(
                "myapp", "MyApp", "1.2.3", "owner", "repo",
            )],
        };
        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 1 must succeed");

        // The operator deletes the discovered link's execute_update row, and
        // a sibling link with qualifier "sib" holds an execute_update row
        // with a NULL config. Only the sibling row matches
        // (host_id, software_item_id, execute_update, ordinal 0) now.
        let execute_row = HostSoftwareItemPlugin::find()
            .filter(host_software_item_plugin::Column::Role.eq("execute_update"))
            .one(&db)
            .await
            .expect("query execute row")
            .expect("execute row must exist");
        HostSoftwareItemPlugin::delete_by_id(execute_row.id)
            .exec(&db)
            .await
            .expect("delete execute row");
        let now = time::OffsetDateTime::now_utc();
        let sibling_hsi_id = Uuid::now_v7();
        host_software_item::ActiveModel {
            id: Set(sibling_hsi_id),
            host_id: Set(host_id),
            software_item_id: Set(execute_row.software_item_id),
            qualifier: Set(Some("sib".to_string())),
            plugin_config_id: Set(None),
            package_identifier: Set(Some("sib".to_string())),
            installed_version: Set(Some("1.0.0".to_string())),
            installed_version_detected_at: Set(Some(now)),
            installed_display_version: Set(None),
            latest_version: Set(None),
            latest_version_fetched_at: Set(None),
            latest_release_metadata: Set(None),
            last_updated_at: Set(None),
            linked_at: Set(now),
            update_category: Set("unknown".to_string()),
            deactivated_at: Set(None),
            last_discovered_at: Set(None),
            discovery_source: Set(None),
            missing_since: Set(None),
        }
        .insert(&db)
        .await
        .expect("insert sibling link");
        let sibling_row_id = Uuid::now_v7();
        host_software_item_plugin::ActiveModel {
            id: Set(sibling_row_id),
            host_id: Set(host_id),
            software_item_id: Set(execute_row.software_item_id),
            host_software_item_id: Set(sibling_hsi_id),
            plugin_config_id: Set(execute_row.plugin_config_id),
            plugin_type: Set(execute_row.plugin_type.clone()),
            role: Set(execute_row.role.clone()),
            ordinal: Set(0),
            package_identifier: Set("sib".to_string()),
            config: Set(None),
            execution_site: Set(execute_row.execution_site.clone()),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .expect("insert sibling execute row");
        let shell_pass = || DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                None,
                Some(serde_json::json!({"version_strip_prefix": "a-v"})),
            )],
        };

        // Pass 2: the NULL sibling row must not receive the fill.
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            shell_pass(),
        )
        .await
        .expect("pass 2 must succeed");
        assert!(conflicts.is_empty(), "pass 2: {conflicts:?}");
        let sibling = HostSoftwareItemPlugin::find_by_id(sibling_row_id)
            .one(&db)
            .await
            .expect("reload sibling row")
            .expect("sibling row must exist");
        assert_eq!(sibling.config, None, "sibling row must stay NULL");

        // Pass 3: a differing sibling override must not read as a conflict
        // of the discovered link.
        let mut sibling: host_software_item_plugin::ActiveModel = sibling.into();
        sibling.config = Set(Some(serde_json::json!({"version_strip_prefix": "sib-v"})));
        sibling.update(&db).await.expect("set sibling override");
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            shell_pass(),
        )
        .await
        .expect("pass 3 must succeed");
        assert!(conflicts.is_empty(), "pass 3: {conflicts:?}");
        let sibling = HostSoftwareItemPlugin::find_by_id(sibling_row_id)
            .one(&db)
            .await
            .expect("reload sibling row")
            .expect("sibling row must exist");
        assert_eq!(
            sibling.config,
            Some(serde_json::json!({"version_strip_prefix": "sib-v"}))
        );
    }

    /// Equal stored values and proposed keys missing from the stored object
    /// are both silent (opt-out), and an empty proposed object neither
    /// fills nor conflicts.
    #[tokio::test]
    async fn per_key_conflict_matrix_silent_cases() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;
        let ops = real_plugin_ops();

        // Pass 1: github stores {"tag_prefix": "v"}; shell stays NULL.
        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                Some(serde_json::json!({"tag_prefix": "v"})),
                None,
            )],
        };
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 1 must succeed");
        assert!(conflicts.is_empty());

        // Pass 2: equal key + extra proposed key (missing from stored =
        // opt-out) on github; empty object on shell.
        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                Some(serde_json::json!({"tag_prefix": "v", "include_prereleases": true})),
                Some(serde_json::json!({})),
            )],
        };
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 2 must succeed");
        assert!(
            conflicts.is_empty(),
            "equal / missing / empty are all silent"
        );

        let links = HostSoftwareItemPlugin::find()
            .all(&db)
            .await
            .expect("reload links");
        assert_eq!(links.len(), 3);
        for link in &links {
            match link.plugin_type.as_str() {
                // Opt-out means no per-key merge: the stored object is
                // untouched, the extra proposed key is NOT added.
                "releases.github" => {
                    assert_eq!(link.config, Some(serde_json::json!({"tag_prefix": "v"})))
                }
                // Empty proposed object never fills.
                "generic.shell" => assert!(link.config.is_none()),
                other => panic!("unexpected plugin type {other}"),
            }
        }
    }

    /// A stored row whose plugin type was manually reassigned conflicts on
    /// the literal "plugin_type" key and stays untouched.
    #[tokio::test]
    async fn plugin_type_mismatch_reports_conflict() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;
        let ops = real_plugin_ops();

        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets(
                "myapp", "MyApp", "1.2.3", "owner", "repo",
            )],
        };
        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 1 must succeed");

        // Simulate a real manual reassignment of the fetch role to homebrew:
        // package managers carry no plugin_config_id. With the github
        // plugin_config_id gone, Phase 1 misses, Phase 3 reuses the existing
        // host_software_item (RoleWriteMode::Upsert), the fetch_releases
        // insert hits uq_hsip_hsi_role_ordinal, and the collision routes into
        // fill_or_detect_conflict. This is the only test of that route.
        let fetch_row = HostSoftwareItemPlugin::find()
            .filter(host_software_item_plugin::Column::Role.eq("fetch_releases"))
            .one(&db)
            .await
            .expect("query fetch row")
            .expect("fetch row must exist");
        let fetch_row_id = fetch_row.id;
        let mut active: host_software_item_plugin::ActiveModel = fetch_row.into();
        active.plugin_type = Set("package-manager.homebrew".to_string());
        active.plugin_config_id = Set(None);
        active.update(&db).await.expect("reassign plugin type");

        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                Some(serde_json::json!({"tag_prefix": "v"})),
                None,
            )],
        };
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 2 must succeed");
        assert_eq!(conflicts.len(), 1);
        let c = &conflicts[0];
        let item = SoftwareItem::find()
            .one(&db)
            .await
            .expect("query software item")
            .expect("software item must exist");
        assert_eq!(c.software_item_id, item.id);
        assert_eq!(c.software_item_name, "MyApp");
        assert_eq!(c.plugin_type, "releases.github");
        assert_eq!(c.key, "plugin_type");
        assert_eq!(c.proposed_value, "releases.github");
        assert_eq!(c.stored_value, "package-manager.homebrew");
        assert_eq!(c.role, "fetch_releases");

        let row = HostSoftwareItemPlugin::find_by_id(fetch_row_id)
            .one(&db)
            .await
            .expect("query fetch row")
            .expect("fetch row must exist");
        assert_eq!(row.plugin_type, "package-manager.homebrew");
        assert!(row.config.is_none(), "conflicting row must stay untouched");
        assert!(
            row.plugin_config_id.is_none(),
            "reassigned row keeps its NULL profile"
        );
    }

    /// The fill path runs the same sensitive-strip sanitizer as the insert
    /// path: a proposed github override carrying auth_token fills only the
    /// non-sensitive keys.
    #[tokio::test]
    async fn fill_path_strips_sensitive_keys() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;
        let ops = real_plugin_ops();

        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets(
                "myapp", "MyApp", "1.2.3", "owner", "repo",
            )],
        };
        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 1 must succeed");

        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                Some(serde_json::json!({"tag_prefix": "v2", "auth_token": "hunter2"})),
                None,
            )],
        };
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 2 must succeed");
        assert!(conflicts.is_empty());

        let fetch_row = HostSoftwareItemPlugin::find()
            .filter(host_software_item_plugin::Column::Role.eq("fetch_releases"))
            .one(&db)
            .await
            .expect("query fetch row")
            .expect("fetch row must exist");
        assert_eq!(
            fetch_row.config,
            Some(serde_json::json!({"tag_prefix": "v2"})),
            "auth_token must be stripped before the fill write"
        );
    }

    /// Inserted role rows carry the link's `host_software_item_id`, the
    /// target's `execution_site` and a fresh `created_at == updated_at`; a
    /// later fill bumps `updated_at` to the fill time.
    #[tokio::test]
    async fn role_rows_carry_link_id_execution_site_and_timestamps() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;
        let ops = real_plugin_ops();

        let with_sites = |mut result: DiscoveryPluginResult| {
            if let Some(discovery) = result.discoveries.first_mut() {
                let mut targets = discovery.targets.iter_mut();
                if let Some(t) = targets.next() {
                    t.execution_site = Some("agent".to_string());
                }
                if let Some(t) = targets.next() {
                    t.execution_site = Some("controller".to_string());
                }
            }
            result
        };

        let before1 = time::OffsetDateTime::now_utc();
        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![with_sites(phs_result_with_two_targets(
                "myapp", "MyApp", "1.2.3", "owner", "repo",
            ))],
        };
        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 1 must succeed");
        let after1 = time::OffsetDateTime::now_utc();

        let hsi = HostSoftwareItem::find().all(&db).await.expect("query hsi");
        assert_eq!(hsi.len(), 1);
        let hsi_id = hsi[0].id;
        let links1 = HostSoftwareItemPlugin::find()
            .all(&db)
            .await
            .expect("load links");
        assert_eq!(links1.len(), 3);
        for link in &links1 {
            assert_eq!(link.host_software_item_id, hsi_id);
            let expected_site = match link.plugin_type.as_str() {
                "releases.github" => "agent",
                "generic.shell" => "controller",
                other => panic!("unexpected plugin type {other}"),
            };
            assert_eq!(link.execution_site, expected_site);
            assert_eq!(link.created_at, link.updated_at);
            assert!(link.created_at >= before1 && link.created_at <= after1);
        }

        let before2 = time::OffsetDateTime::now_utc();
        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![with_sites(phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                Some(serde_json::json!({"tag_prefix": "v"})),
                Some(serde_json::json!({"version_strip_prefix": "v"})),
            ))],
        };
        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 2 must succeed");

        let links2 = HostSoftwareItemPlugin::find()
            .all(&db)
            .await
            .expect("reload links");
        assert_eq!(links2.len(), 3);
        for link in &links2 {
            let first = links1
                .iter()
                .find(|l| l.id == link.id)
                .expect("same row as pass 1");
            assert!(link.config.is_some(), "every row must be filled");
            assert!(link.updated_at >= first.updated_at);
            assert!(link.updated_at >= before2, "fill must stamp the fill time");
            assert_eq!(link.created_at, first.created_at);
            assert_eq!(link.execution_site, first.execution_site);
        }
    }

    /// A stored config whose root is not an object is not per-key
    /// comparable: the stored row wins silently.
    #[tokio::test]
    async fn non_object_stored_config_is_left_alone_without_conflict() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;
        let ops = real_plugin_ops();

        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets(
                "myapp", "MyApp", "1.2.3", "owner", "repo",
            )],
        };
        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 1 must succeed");

        let fetch_row = HostSoftwareItemPlugin::find()
            .filter(host_software_item_plugin::Column::Role.eq("fetch_releases"))
            .one(&db)
            .await
            .expect("query fetch row")
            .expect("fetch row must exist");
        let fetch_row_id = fetch_row.id;
        let mut active: host_software_item_plugin::ActiveModel = fetch_row.into();
        active.config = Set(Some(serde_json::json!("legacy-string")));
        active.update(&db).await.expect("seed non-object config");

        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![phs_result_with_two_targets_and_overrides(
                "myapp",
                "MyApp",
                "1.2.3",
                "owner",
                "repo",
                Some(serde_json::json!({"tag_prefix": "v"})),
                None,
            )],
        };
        let conflicts = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 2 must succeed");
        assert!(conflicts.is_empty());

        let row = HostSoftwareItemPlugin::find_by_id(fetch_row_id)
            .one(&db)
            .await
            .expect("query fetch row")
            .expect("fetch row must exist");
        assert_eq!(row.config, Some(serde_json::json!("legacy-string")));
    }

    /// A role insert failing with a non-unique database error must fail the
    /// whole discovery pass instead of being swallowed like a unique
    /// collision.
    #[tokio::test]
    async fn config_id_role_insert_fk_error_fails_discovery() {
        let db = setup_db().await;
        let tenant_id = Uuid::now_v7();
        let host_id = Uuid::now_v7();
        let agent_id = Uuid::now_v7();
        let pc_id = Uuid::now_v7();
        insert_tenant(&db, tenant_id).await;
        insert_host(&db, host_id, tenant_id).await;
        insert_plugin_config(&db, pc_id, tenant_id).await;
        let ops = real_plugin_ops();

        let result_for = |plugin_config_id: Uuid| DiscoveryPluginResult {
            plugin_type: plugin_ids::PACKAGE_MANAGER_HOMEBREW.clone(),
            plugin_config_id: Some(plugin_config_id),
            error: None,
            discoveries: vec![uptrakit_wire::DiscoveredSoftware {
                package_identifier: "wget".to_string(),
                name: "Wget".to_string(),
                installed_version: "1.21.4".to_string(),
                targets: vec![],
                extra: None,
                featured: false,
                qualifier: None,
                plugin_package_identifier: None,
                installed_display_version: None,
            }],
        };
        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![result_for(pc_id)],
        };
        process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await
        .expect("pass 1 must succeed");

        // The operator removes every role row; the link survives, so the
        // next pass re-inserts them. Report the same item under a profile
        // that does not exist: the link write is unaffected, but each role
        // insert violates the plugin_config_id foreign key (a database
        // error that is not a unique violation).
        HostSoftwareItemPlugin::delete_many()
            .exec(&db)
            .await
            .expect("delete role rows");
        let payload = DiscoveryResultsPayload {
            host_machine_id: host_id.to_string(),
            results: vec![result_for(Uuid::now_v7())],
        };
        let result = process_discovery_results(
            &db,
            &test_emitter(),
            agent_id,
            tenant_id,
            host_id,
            &ops,
            payload,
        )
        .await;
        assert!(result.is_err(), "non-unique insert error must propagate");
    }
}
