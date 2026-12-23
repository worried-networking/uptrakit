# Plugin System Architecture

This document describes the architecture of the Uptrakit plugin system: how plugins are declared
and discovered, how they relate to software items and host assignments, the plugin discovery flow,
how new capabilities are added, and the relationship between first-party plugin crates.

## Overview

Plugins are first-party modules that define how Uptrakit detects, tracks, and updates software on
managed hosts. The plugin system uses a **descriptor/catalog** model built around three pillars:

1. **`PluginDescriptor`** -- a `'static` struct that every plugin exports via the `declare_plugin!`
   macro. It carries identity, config operations, role creation function pointers, and optional
   sections (surfaces, type settings, sudo commands, migrations).
2. **`PluginCatalog`** -- a runtime index built from `all_descriptors()` (a plain `Vec` of
   `&'static PluginDescriptor`). It manages singleton transports and lifecycle plugins, aggregates
   plugin surface registrations, and implements the six focused `PluginOps` traits.
3. **Role traits** -- focused `async_trait` interfaces (`Discoverer`, `VersionDetector`,
   `ReleaseFetcher`, etc.) that plugins implement for the roles they support.

The system is composed of:

- **`uptrakit-plugin-infrastructure-core`** (`crates/plugins/infrastructure/core/`) -- the
  `PluginDescriptor` struct, `PluginMeta` trait, role traits, `HostRuntime` abstraction,
  `HostRequirements`, `PluginCapability` enum, `declare_plugin!` macro, `PluginCatalog`, and the
  six `PluginOps` traits.
- **First-party plugin crates** (`crates/plugins/*/`) -- one crate per plugin type, each exporting
  a `pub static DESCRIPTOR: PluginDescriptor` via `declare_plugin!`.
- **`uptrakit-plugin-infrastructure-registry`** (`crates/plugins/infrastructure/registry/`) -- the
  `all_descriptors()` function that assembles the authoritative list, `build_catalog()` entry
  point, and sudo command collection.

## Plugin Identity: `PluginTypeId`

Plugin types are identified by `PluginTypeId`, a newtype wrapping `Cow<'static, str>`. Well-known
constants live in the `plugin_ids` module (e.g., `plugin_ids::PACKAGE_MANAGER_APT`,
`plugin_ids::RELEASES_GITHUB`). The `PluginTypeId` replaces the old `PluginType` enum, making
plugin identity open-ended without requiring enum variant additions.

Every plugin struct implements the `PluginMeta` trait:

```rust
pub trait PluginMeta: Send + Sync + 'static {
    fn plugin_type_id(&self) -> PluginTypeId;
}
```

The `declare_plugin!` macro generates this implementation automatically using
`PluginTypeId::from_static(type_id)` (zero allocation for `&'static str` constants).

## How Plugins Relate to Software Items and Host Assignments

Each software item in Uptrakit has one or more **host assignments** (`host_software_items`). A host
assignment links a software item to a specific host and tracks per-host state such as
`installed_version` and `latest_version`.

### Role-Based Plugin Assignments

Each host assignment has **plugin assignments** (`host_software_item_plugins`), one per
**plugin role**:

| Role             | String value       | Responsibility                                                                 |
| :--------------- | :----------------- | :----------------------------------------------------------------------------- |
| `DetectVersion`  | `detect_version`   | Detect the currently installed version on the agent host.                      |
| `FetchReleases`  | `fetch_releases`   | Fetch the latest available version from an upstream source.                    |
| `ExecuteUpdate`  | `execute_update`   | Execute the actual software update on the agent host.                          |
| `PreUpdateHook`  | `pre_update_hook`  | Run logic before an update; can abort. Multiple allowed, ordered by `ordinal`. |
| `PostUpdateHook` | `post_update_hook` | Run logic after an update; non-fatal. Multiple allowed, ordered by `ordinal`.  |

Each plugin assignment row carries:

- `plugin_type` -- the plugin type string (e.g. `package-manager.apt`).
- `plugin_config_id` -- optional; which plugin config to use for this role (nullable since type
  settings may suffice).
- `package_identifier` -- the package name or image reference within that plugin.
- `config` -- optional per-host JSON override merged on top of the profile config and type settings. Must not carry
  sensitive fields (see below).
- `execution_site` -- where the operation runs: `auto` (default), `agent`, or `controller`.
- `role` -- one of the role strings above.
- `ordinal` -- ordering within the same role. Used by hook roles (`pre_update_hook`,
  `post_update_hook`) to control execution order; always 0 for other roles.

This design allows **mix-and-match** plugin configurations per role. For example, a host could use
an APT plugin for `detect_version`, a GitHub plugin for `fetch_releases`, and a custom script
plugin for `execute_update` -- all for the same software item.

A **plugin config** (`plugin_configs` table) stores the serialized configuration for a specific
plugin type (e.g. a GitHub Releases config with `auth_token` and `tag_strip_prefix`, or a Homebrew
config with `package_type`). Multiple plugin assignments can share the same plugin config.
The `owner/repo` identifying a GitHub repository is **not** part of the plugin config -- it is the
`package_identifier` on the software item host assignment, allowing one GitHub config to serve
all tracked repositories.

### Layer-3 overrides carry no secrets

A layer-3 (per-host) override cannot carry sensitive fields: the server rejects any
`host_software_item_plugins.config` write whose value at a sensitive path (per the plugin's form
schema or `sensitive_paths`) is non-empty, with an HTTP 400 pointing the caller at a per-host
plugin config profile instead. Per-host credentials therefore go through a per-host **plugin
config profile** (a dedicated `plugin_configs` row assigned only to that host), never through
`config_override`. See [secrets-and-encryption.md](../security/secrets-and-encryption.md) for the
storage-layer rationale.

This also constrains **type-only ("Inline") assignments** -- a role assignment with no
`plugin_config_id` and no `plugin_config`, where `host_software_item_plugins.config` merges onto
the plugin type's built-in defaults instead of a profile row. With no profile, the override _is_
the whole effective config, so after the sensitive-field reject a type-only assignment can carry no
credential at all. A plugin whose config has a **required** sensitive field cannot be assigned
inline and must use a profile -- `infrastructure.proxmox` is one such plugin today
(`api_token` is `.required().sensitive()`), but its `ReleaseFetcher`/`UpdateExecutor` role impls are
deliberate non-functional stubs (it drives everything through surfaces instead), so an inline
assignment of it carries no working workload. A future plugin with a required sensitive field _and_
functional role impls would be genuinely unassignable inline and would need a per-host plugin
config profile.

### Plugin Role Enum

The `PluginRole` enum (`crates/shared/types/src/plugin_role.rs`) is `#[non_exhaustive]` and
forward-compatible over the wire:

```rust
#[non_exhaustive]
pub enum PluginRole {
    DetectVersion,
    FetchReleases,
    ExecuteUpdate,
    PreUpdateHook,
    PostUpdateHook,
    /// Unknown role from a newer peer -- deserialized via From<String>, never fails.
    Other(String),
}
```

- **Serde deserialization is infallible**: unknown role strings (e.g. from a newer server) become
  `Other(String)` rather than a parse error, allowing older agents to survive rolling upgrades.
- **`FromStr` is fallible**: used in API validation and URL parameter parsing where unknown roles
  should be rejected.

### Plugin Instance Creation Flow

When Uptrakit needs to check or update a software item on a host, it:

1. Loads the host assignment and its plugin assignments for the relevant role(s).
2. For each role, resolves the effective config by merging three layers: type settings (from
   `plugin_type_settings`), profile config (from `plugin_configs`), and per-assignment config
   (from `host_software_item_plugins.config`) via `resolve_effective_config()`.
3. Looks up the `PluginDescriptor` via `get_descriptor(plugin_type_str)` and accesses the
   appropriate `RoleSlot` (e.g., `desc.roles.version_detector`).
4. Calls the slot's `create` function pointer with the merged config JSON and an
   `Arc<dyn HostRuntime>`, which synchronously returns a `Box<dyn RoleTrait>`.
5. Runs the relevant method (`detect_installed_version`, `fetch_releases`,
   `execute_update`, etc.) on the returned role trait object.

### Two-Tier Config Model: Type Settings vs. Plugin Configs

Plugin configuration splits into two tiers. **Type settings** are tenant-level defaults per plugin
type -- discovery preferences and behavioral defaults (e.g. APT `discovery_filter`, Homebrew
`package_type`) that apply to all instances of a plugin type within a tenant. **Plugin configs**
are named configuration profiles storing credentials, API endpoints, and other per-profile
settings that vary between configurations.

The `plugin_type_settings` table (`crates/shared/db/src/entity/plugin_type_setting.rs`) stores one
row per `(tenant_id, plugin_type)` pair with a JSON `config` column. When no row exists, the
plugin type's built-in defaults apply. This is the broadest layer in the three-layer merge
performed by `resolve_effective_config()` (step 2 above): type settings, then profile config, then
per-assignment config, each shallow-merged on top of the previous so narrower layers override
matching fields from broader ones.

All plugin configs implement the `PluginConfig` trait (unified form schema + secret masking,
replacing the old separate `ConfigFormSchema` and `SecretMasking` traits). Plugins that support
type settings additionally implement the `TypeSettings` trait:

- `type_settings_form_schema() -> Vec<FormField>` -- form field definitions for the type settings
  UI (e.g. `discovery_filter` for APT, `package_type` for Homebrew).
- `type_settings_sample() -> serde_json::Value` -- sample/default JSON for the type settings.

The `declare_plugin!` macro (with `type_settings: true`) wires `TypeSettings` into the
`PluginDescriptor`, plus the `PluginOps` trait methods `type_settings_form_schema_str()` and
`type_settings_sample_for_str()` for trait-object dispatch. The `PluginTypeInfo` response (from
`GET /api/v1/plugin-types`) includes `type_settings_form_fields` and `type_settings_sample` fields
so the frontend can render a settings form.

Type settings have their own CRUD surface, scoped to the tenant and keyed by plugin type rather
than by config ID:

| Method   | Path                                        | Behavior                                         |
| :------- | :------------------------------------------ | :----------------------------------------------- |
| `GET`    | `/api/v1/plugin-type-settings`              | List all plugin types with active type settings. |
| `GET`    | `/api/v1/plugin-type-settings/:plugin_type` | Get the current type settings for a plugin type. |
| `PUT`    | `/api/v1/plugin-type-settings/:plugin_type` | Upsert type settings (create or update).         |
| `DELETE` | `/api/v1/plugin-type-settings/:plugin_type` | Reset to built-in defaults (deletes the row).    |

`GET` endpoints require the `settings:read` or `system.settings:manage` action; `PUT`/`DELETE`
require `system.settings:manage` (`CanManageSystemSettings`). Handlers live in
`crates/ui/web-api/src/routes/plugin_type_settings.rs`; the merge itself is implemented in
`crates/ui/web-api-queries/src/queries/plugin_configs.rs`.

### Instance-scoped plugin enablement

An Instance-scoped plugin's runtime functionality is governed by **effective enablement**
(ADR-0033): effective = boot catalog state ∧ live snapshot state. Disabling takes effect
immediately (surfaces and transports close); enabling stays pending until restart. An absent
`instance_plugin_setting` row means disabled — deliberately: there is no seeding and no migration,
and the admin UI lists Instance plugins from descriptors regardless of row.

### Per-Host Latest Version Tracking

The `available_versions` table has been removed. Latest version information is now tracked
per-host on `host_software_items.latest_version` (with `latest_version_fetched_at` and
`latest_release_metadata`). This reflects the reality that different hosts may see different
latest versions depending on their `fetch_releases` plugin and execution site.

## Plugin Discovery Flow

When a host registers (or discovery is manually triggered), the controller sends a
`discover_software` wire message to the agent:

```json
{
  "type": "discover_software",
  "host_machine_id": "...",
  "plugins": [
    { "plugin_config_id": "...", "plugin_type": "package-manager.homebrew", "config": {...} },
    { "plugin_config_id": null, "plugin_type": "package-manager.apt", "config": {} }
  ]
}
```

`plugin_config_id` is `null` for auto-discovery runs where no pre-existing plugin config exists. The
agent uses a default/empty config and plugins emit `DiscoveryTarget` values inside each
`DiscoveredSoftware` item's `targets` array. The controller creates the appropriate `PluginConfig`
records from these structured targets.

The agent looks up the `PluginDescriptor` via `get_descriptor()`, accesses the `Discoverer` role
slot, and creates an instance with the config and `HostRuntime`. It then calls
`discover_software()` on the `Discoverer` trait object.

Discovery results are sent back in a `discovery_results` message. The controller processes these in
`process_discovery_results()` using a generic, target-based flow:

1. **Target-based path** (non-empty `targets`): For each `DiscoveryTarget`, find-or-create the
   plugin config matching `(plugin_type, plugin_config)`, then create role assignments per
   `target.roles`.
2. **Config-ID path** (empty `targets`, `plugin_config_id` set): Use the discovering plugin's own
   config for all three roles.

This eliminates all plugin-specific synthesis logic from the web-API layer. Plugins are responsible
for emitting the correct `DiscoveryTarget` values that describe how their discovered items should be
tracked.

## The `declare_plugin!` Macro

Every plugin crate exports a `pub static DESCRIPTOR: PluginDescriptor` generated by
`declare_plugin!`. The macro replaces the old `register_plugins!` registry macro. Instead of
centralized dispatch code generation, each plugin declares itself independently and the registry
assembles them via `all_descriptors()`.

```rust
declare_plugin!(AptPlugin, AptConfig, "package-manager.apt", {
    display_name: "APT Package Manager",
    family: PluginFamily::Software,
    config_model: ConfigModel::PluginConfig,
    host_requirements: HostRequirements::POSIX,
    roles: [
        Discoverer,
        VersionDetector,
        ReleaseFetcher,
        PackageIndexer { host_requirements: HostRequirements::POSIX_PRIVILEGED },
        UpdateExecutor { host_requirements: HostRequirements::POSIX_PRIVILEGED },
    ],
    sudo: apt_sudo_commands,
});
```

The macro generates:

- **`impl PluginMeta`** -- returns `PluginTypeId::from_static(type_id)`.
- **Compile-time trait assertions** -- verifies the plugin struct implements all declared role
  traits (e.g., `Discoverer`, `VersionDetector`). A missing impl is a compile error.
- **Config delegation functions** -- `validate`, `normalize`, `sample`, `form_schema`,
  `validate_identifier` -- all delegating to the `PluginConfig` trait on the config type. Secret
  masking is not part of this delegation: it is a schema-driven, key-set operation
  (`PluginConfigOps::mask_config_secrets` / `restore_config_secrets`) over the plugin's
  `sensitive_paths` -- see [plugin-guidelines.md](plugin-guidelines.md#secret-masking).
- **Per-role creation functions** -- `create_discoverer`, `create_version_detector`, etc. Each
  deserializes the config JSON and calls `Plugin::new(config, runtime)`.
- **`pub static DESCRIPTOR: PluginDescriptor`** -- the assembled descriptor with all fields
  populated from the macro arguments.

The `all_descriptors()` function in the registry crate returns the authoritative list:

```rust
pub fn all_descriptors() -> Vec<&'static PluginDescriptor> {
    let mut descs = vec![
        &uptrakit_plugin_releases_github::DESCRIPTOR,
        &uptrakit_plugin_package_manager_apt::DESCRIPTOR,
        // ... all compiled-in plugins
    ];
    #[cfg(feature = "notifications-webhook")]
    descs.push(&uptrakit_notification_plugin_webhook::DESCRIPTOR);
    descs
}
```

To add a new plugin: create a crate, use `declare_plugin!`, and add one line to
`all_descriptors()`.

Process scope is data, not a predicate: `surfaces`/`migrations` are read only by the controller,
`agent_surfaces`/`agent_migrations` only by the agent-ssh runtime. A plugin populates every field its compiled code
supports; the consuming process selects the field it owns. Never gate a descriptor field's contents on a feature
predicate — see [ADR-0032](../adr/0032-plugin-contribution-monotonicity.md).

### Test-Only Feature-Gated Descriptors

For deterministic controller-side failure-path integration tests, the registry includes a
`test-support` feature gate that adds two test-only descriptors to `all_descriptors()`:
`__test_fetch_fail` and `__test_per_item_fail`.

- Their corresponding `PluginTypeId` constants (`plugin_ids::TEST_FETCH_FAIL`,
  `plugin_ids::TEST_PER_ITEM_FAIL`) are defined behind `#[cfg(feature = "test-support")]`.
- They are intentionally excluded from `plugin_ids::ALL` so production/always-on invariants remain
  unchanged.
- The `descriptors_subset_of_known_ids` registry test conditionally extends its known-ID set with
  these two IDs only when `test-support` is enabled.
- These descriptors are manually constructed in `registry/src/test_support.rs` (not generated via
  `declare_plugin!`) because they are test infrastructure, not first-party plugin crates.

This carve-out is deliberate: it keeps deterministic failure-path fixtures out of the production catalog.

## Plugin Families

The `PluginFamily` enum categorizes plugins for UI grouping and catalog queries:

| Family           | Description                                  | Examples                      |
| :--------------- | :------------------------------------------- | :---------------------------- |
| `Software`       | Version detection, release fetching, updates | APT, Homebrew, GitHub, Docker |
| `Hook`           | Pre/post-update lifecycle hooks              | Shell Hook, Systemd Hook      |
| `Notification`   | Notification delivery channels               | Webhook, Telegram, Email      |
| `Infrastructure` | Host lifecycle, guest execution              | Proxmox                       |
| `Enhancement`    | Controller-side item enrichment              | Dashboard Icons               |

## Plugin Capabilities

The `PluginCapability` enum defines the optional behaviors a plugin may support. Capabilities are
automatically derived from declared roles by the `declare_plugin!` macro, with optional
`extra_capabilities` for capabilities not tied to a role.

| Capability                    | Derived from role       | Description                                            |
| :---------------------------- | :---------------------- | :----------------------------------------------------- |
| `DiscoverLocalSoftware`       | `Discoverer`            | Enumerate locally installed software.                  |
| `DetectHostCompatibility`     | `Discoverer`            | Determine if plugin is applicable to the current host. |
| `VersionDetection`            | `VersionDetector`       | Detect installed versions.                             |
| `ReleaseFetching`             | `ReleaseFetcher`        | Fetch upstream releases.                               |
| `RefreshPackageIndex`         | `PackageIndexer`        | Refresh local package index (e.g. `apt update`).       |
| `UpdateExecution`             | `UpdateExecutor`        | Execute software updates.                              |
| `UpdateLifecycle`             | `LifecycleHook`         | Pre/post-update hooks.                                 |
| `NotificationDelivery`        | `NotificationTransport` | Deliver notification messages.                         |
| `SoftwareItemLifecycle`       | `SoftwareItemLifecycle` | React to software item lifecycle events.               |
| `ControllerSideFetchReleases` | (extra)                 | `fetch_releases()` can run on the controller.          |
| `ConfigTest`                  | (config_test)           | Plugin supports config testing.                        |

### `ControllerSideFetchReleases` Capability

Plugins that declare `ControllerSideFetchReleases` (via `extra_capabilities`) signal that their
`fetch_releases()` implementation does not require any local system state -- no package index, no
filesystem access, no local commands. This means the controller can call `fetch_releases()` directly
rather than delegating to an agent.

Current plugins with this capability:

| Plugin          | Reason                                                                    |
| :-------------- | :------------------------------------------------------------------------ |
| `GitHubPlugin`  | Fetches releases via the GitHub REST API -- pure HTTP calls.              |
| `GitLabPlugin`  | Fetches releases via the GitLab REST API -- pure HTTP calls.              |
| `ForgejoPlugin` | Fetches releases via the Forgejo REST API -- pure HTTP calls.             |
| `DockerPlugin`  | Queries OCI registry tag lists via HTTP -- no local Docker daemon needed. |

Plugins **without** this capability (e.g. `HomebrewPlugin`, `AptPlugin`) require a local package
index and must always run `fetch_releases()` on the agent.

#### Docker `daemon` Feature Gate

The `uptrakit-plugin-releases-docker` crate has a `daemon` feature (enabled by default) that
gates the bollard Docker client and local Docker operations (`DiscoverLocalSoftware`). Controller
builds disable this feature (`default-features = false`) since the controller only needs
`fetch_releases()` (HTTP-based registry queries), not local Docker daemon access. Agent builds
enable it by default. This avoids pulling the heavy bollard + TLS dependency chain into the
controller binary.

### Execution Site Decision Logic

The `execution_site` field on each plugin assignment controls where the operation runs. The three
values are:

| Value        | Behaviour                                                                                                                                                                                                                                                                                                                                                                                                                      |
| :----------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `auto`       | **Default.** The system decides based on plugin capabilities. For the `fetch_releases` role: if the plugin declares `ControllerSideFetchReleases`, the controller runs `fetch_releases()` once per unique `(plugin_config_id, package_identifier)` and propagates the result to all hosts sharing that combination. Otherwise, the agent runs it. For `detect_version` and `execute_update` roles, the agent always runs them. |
| `agent`      | Force agent-side execution regardless of plugin capabilities. Useful when the controller cannot reach the upstream source (e.g. registry behind a firewall accessible only from the agent host).                                                                                                                                                                                                                               |
| `controller` | Force controller-side execution. Only valid for the `fetch_releases` role. The controller creates a plugin instance with a `ControllerRuntime` and calls `fetch_releases()` directly.                                                                                                                                                                                                                                          |

The version check executor runs in two phases:

1. **Phase A -- Controller-side `fetch_releases`:** Queries `host_software_item_plugins` rows with
   `role = 'fetch_releases'` that resolve to controller-side execution (`execution_site =
'controller'`, or `execution_site = 'auto'` with `ControllerSideFetchReleases`). Groups by
   `(plugin_config_id, package_identifier)` to deduplicate API calls, then stores the result in
   `host_software_items.latest_version`.
2. **Phase B -- Agent-side assignments:** Builds `VersionCheckAssignment` per
   `(service_id, host_machine_id)` group using `detect_version` role plugins and `fetch_releases`
   role plugins that resolve to agent-side execution. Sends `CheckVersions` wire messages as before.

### Adding a New Capability

To add a new capability to the plugin system:

1. Add a new variant to the `PluginCapability` enum in
   `crates/plugins/infrastructure/core/src/types.rs`. The enum is `#[non_exhaustive]`.
2. If the capability maps to a new role trait, add the trait to
   `crates/plugins/infrastructure/core/src/roles.rs` and add the corresponding `RoleSlot` field
   to `RoleCreators`, a macro arm to `__set_role_field!` and `__define_role_creator!`, and a
   `__accumulate_role_caps!` arm.
3. If the capability is independent of a role, use `extra_capabilities` in `declare_plugin!`.
4. Implement the new trait or capability in the plugin crates that should support it.
5. Update this document with the new capability description.

## Host Compatibility Detection

Plugins implementing the `Discoverer` trait include a `detect_host_compatibility()` method
(default: `Compatible`) that allows the agent to skip discovery and version checks for plugins
that are not applicable to the current host. The method returns `HostCompatibility`:

- `Compatible` -- the plugin can run on this host.
- `Incompatible(reason)` -- the plugin is not applicable; include a human-readable reason.

Current implementations:

| Plugin           | Check performed                              |
| :--------------- | :------------------------------------------- |
| `AptPlugin`      | `which apt-get` -- compatible if exit code 0 |
| `HomebrewPlugin` | `which brew` -- compatible if exit code 0    |

The controller can use compatibility results to surface per-host plugin status in the UI (planned).

## Host Runtime Abstraction

Plugins receive `Arc<dyn HostRuntime>` at construction time instead of a direct
`Arc<dyn CommandExecutor>`. The `HostRuntime` trait provides an extensible abstraction over the
execution environment:

```rust
pub trait HostRuntime: Send + Sync + 'static {
    fn capabilities(&self) -> &HostCapabilities;
    fn as_any(&self) -> &dyn std::any::Any;
}
```

Plugins downcast to the concrete runtime they need via `as_any()`. Two implementations exist:

| Runtime             | Used by                           | Provides                                                |
| :------------------ | :-------------------------------- | :------------------------------------------------------ |
| `PosixHostRuntime`  | Agent-side plugins on POSIX hosts | `Arc<dyn CommandExecutor>` via `executor()`             |
| `ControllerRuntime` | Controller-side `fetch_releases`  | `CatalogConfig`, shared HTTP client, cancellation token |

The convenience helper `require_posix_executor(runtime)` performs the downcast and returns the
executor, or a clear error if the runtime is not POSIX. POSIX plugins use this in their `new()`
constructor:

```rust
impl AptPlugin {
    pub fn new(config: AptConfig, runtime: Arc<dyn HostRuntime>) -> Result<Self> {
        let executor = require_posix_executor(runtime.as_ref())?;
        Ok(Self { config, executor })
    }
}
```

Plugin construction is **synchronous** (`fn new(config, runtime) -> Result<Self>`). The
`construct_host_runtime()` function is the single dispatch point for runtime type selection,
currently always returning `PosixHostRuntime`. When non-POSIX host types are added (e.g.,
RouterOS), this function dispatches based on the host's `OsFamily`.

See [Host Runtime](host-runtime.md) for the full design rationale.

## Host Requirements

`HostRequirements` specifies what a role needs from its target host: compatible OS families,
required host features, and whether the role is controller-only. Requirements live **per-role**
on `RoleSlot`, not on the descriptor as a whole. This allows a single plugin to have roles with
different requirements.

Named constants cover common cases:

| Constant                             | OS families           | Features                              | Controller-only |
| :----------------------------------- | :-------------------- | :------------------------------------ | :-------------: |
| `HostRequirements::POSIX`            | Linux, macOS, FreeBSD | `POSIX_SHELL`                         |       No        |
| `HostRequirements::POSIX_PRIVILEGED` | Linux, macOS, FreeBSD | `POSIX_SHELL`, `PRIVILEGE_ESCALATION` |       No        |
| `HostRequirements::CONTROLLER_ONLY`  | any                   | none                                  |       Yes       |

Per-role overrides in `declare_plugin!`:

```rust
roles: [
    Discoverer,                                                  // uses descriptor default
    PackageIndexer { host_requirements: HostRequirements::POSIX_PRIVILEGED },  // override
    UpdateExecutor { host_requirements: HostRequirements::POSIX_PRIVILEGED },  // override
]
```

Validation is performed at assignment time by `validate_role_compatibility()` on
`PluginMetadataOps`, using the host's `HostCapabilities`.

## The `PluginOps` Trait Family

The old monolithic `PluginOps` god trait (21 methods) is split into six focused traits.
`PluginCatalog` implements all six. Most consuming code should depend on the narrowest trait
it actually needs.

| Trait                                           | Responsibility                                                           |
| :---------------------------------------------- | :----------------------------------------------------------------------- |
| `PluginMetadataOps`                             | Descriptor lookup, known type IDs, capability queries, host requirements |
| `PluginConfigOps` (extends `PluginMetadataOps`) | Config validation, secret masking, form schemas, type settings           |
| `PluginSurfaceActionOps`                        | Surface action routing                                                   |
| `PluginSurfaceOps`                              | Plugin-owned shared-surface provider registrations                       |
| `NotificationOps`                               | Notification transport lookup, supported types                           |
| `SoftwareItemLifecycleOps`                      | Fire `on_software_item_created` across all lifecycle plugins             |

A blanket `PluginOps` alias combines all six for the few places that need the full surface
(e.g., `AppState`):

```rust
pub trait PluginOps:
    PluginMetadataOps + PluginConfigOps + PluginSurfaceActionOps + PluginSurfaceOps
    + NotificationOps + SoftwareItemLifecycleOps {}
```

`PluginSurfaceOps::surface_registrations()` is the plugin-side bridge into the shared surface
runtime. The controller bootstraps these registrations into `SurfaceRegistry` at startup, then the
normal `/api/v1/surfaces/*` and frontend shared renderer path handle UI delivery.

## Update Lifecycle Hooks

Update lifecycle hooks are standalone plugin assignments with roles `PreUpdateHook` and
`PostUpdateHook`. They implement the `LifecycleHook` trait and are executed by
`agent-core` as part of the update pipeline.

Order of operations during an update:

1. **Pre-update hook plugins** (ordered by `ordinal` ASC) -- each calls `execute_pre_hook()`.
   First failure aborts the update.
2. Attestation gate (if applicable).
3. Main update execution (`execute_update()`).
4. **Post-update hook plugins** (ordered by `ordinal` ASC) -- each calls `execute_post_hook()`
   with `update_succeeded` set. Errors are logged as warnings, non-fatal.
5. Version detection (`detect_installed_version()`).

The `UpdateLifecycleContext` passed to hook plugins contains `package_identifier`, `to_version`,
`from_version`, `release_info`, and `update_succeeded` (`None` during pre-hooks, `Some(bool)`
during post-hooks).

See [Update Lifecycle Plugins](update-hooks.md) for full details on the systemd and shell
hook plugins.

## Infrastructure Plugins via `InfraBundle`

Infrastructure plugins (e.g., Proxmox) manage host lifecycle, state reporting, and guest
execution. They use the same `declare_plugin!` macro as all other plugins, with the `infra`
section specifying an `InfraSlot`:

```rust
declare_plugin!(ProxmoxPlugin, ProxmoxConfig, "infrastructure.proxmox", {
    display_name: "Proxmox VE",
    family: PluginFamily::Infrastructure,
    config_model: ConfigModel::PluginConfig,
    roles: [],
    infra: {
        create: create_proxmox_bundle,
        host_requirements: HostRequirements::new(&[OsFamily::Linux], &[], false),
        capabilities: &[PluginCapability::InfraLifecycle],
    },
});
```

The `InfraSlot.create` function returns an `InfraBundle` -- a struct of optional narrow trait
objects:

| Trait           | Responsibility                                                         |
| :-------------- | :--------------------------------------------------------------------- |
| `HostLifecycle` | Bootstrap detection, sync, post-report hooks                           |
| `HostReport`    | Check whether infra state exists for a host                            |
| `GuestExec`     | Execute commands inside guest VMs, handle service-side surface actions |

All three traits are `#[cfg(feature = "agent-infra")]`-gated. The `InfraBundle` carries `Option`
for each, so an infrastructure plugin can implement any subset. The catalog creates all infra
bundles at startup via `create_infra_bundles()`.

## Notification Plugins

Notification plugins use the same `declare_plugin!` macro and `PluginDescriptor` struct as
software plugins. They declare a `notification_transport` creation function and the
`NotificationTransport` role:

```rust
declare_plugin!(WebhookPlugin, WebhookConfig, "notifications.webhook", {
    display_name: "Webhook",
    family: PluginFamily::Notification,
    config_model: ConfigModel::NotificationChannel,
    roles: [NotificationTransport],
    notification_transport: create_webhook_transport,
    surfaces: {
        registrations: webhook_plugin_surfaces,
    },
});
```

`surfaces:` is the single source for a plugin's surface and interaction registrations (ADR-0028): the
`registrations` fn returns `Vec<PluginSurfaceRegistration>`, where each interaction is a
`RegisteredInteraction::new(descriptor, delivery)` pairing a wire `InteractionDescriptor` with an
`InteractionDelivery` (`PluginHandled(handler)` dispatches to a plugin fn; `ControllerExecutor` marks an
interaction executed entirely by controller-side code, and requires a matching row in
`CONTROLLER_LOCAL_EXECUTOR_TABLE` — see [Unified plugin registration
model](surfaces.md#unified-plugin-registration-model)). `descriptor.transport` is always derived from the
delivery by `RegisteredInteraction::new` — never authored directly.

Notification transports are **singletons** created at catalog construction time. The `PluginCatalog`
stores them as `Arc<dyn NotificationTransport>` and exposes them via the `NotificationOps` trait.
Each transport's `deliver()` method receives the channel-specific config JSON and settings JSON at
call time.

Feature flags gate notification plugins in the registry: `notifications-webhook` (default),
`notifications-telegram`, `notifications-email`. These propagate as feature flags through web-api
and controller crates.

## Enhancement Plugins

Enhancement plugins react to software item lifecycle events on the controller side. They use the
`SoftwareItemLifecycle` role to enrich items after creation (e.g., fetching dashboard icons).

```rust
declare_plugin!(DashboardIconsPlugin, DashboardIconsConfig, "enhancement.dashboard-icons", {
    display_name: "Dashboard Icons",
    family: PluginFamily::Enhancement,
    config_model: ConfigModel::None,
    roles: [SoftwareItemLifecycle],
    software_item_lifecycle: create_dashboard_icons,
});
```

Enhancement plugins are **singletons** created at catalog construction time. The catalog fires
`on_software_item_created` across all registered lifecycle plugins when a new software item is
created, merging any `SoftwareItemPatch` results (e.g., setting `icon_url`).

## `CatalogConfig`

`CatalogConfig` provides shared deployment-level resources to singleton plugin constructors:

| Field                | Feature gate | Description                                                        |
| :------------------- | :----------- | :----------------------------------------------------------------- |
| `allow_private_urls` | always       | Whether HTTP clients allow private/loopback addresses              |
| `http_client`        | `catalog`    | Pre-configured `reqwest::Client` with SSRF protection and timeouts |
| `cancellation_token` | `catalog`    | `CancellationToken` for graceful shutdown of background tasks      |

The struct is always compiled (not feature-gated) so that `CreateTransportFn` and
`CreateEnhancementFn` type signatures are visible in all plugin crates. Feature-gated fields
only exist when the `catalog` feature is active (controller builds).

## First-Party Plugin Crates

| Plugin type                        | Crate                                              | Family         | Discovery | Controller-side fetch | Host compat | Lifecycle hooks |
| :--------------------------------- | :------------------------------------------------- | :------------- | :-------: | :-------------------: | :---------: | :-------------: |
| `releases.github`                  | `uptrakit-plugin-releases-github`                  | Software       |    No     |          Yes          |     No      |       No        |
| `releases.gitlab`                  | `uptrakit-plugin-releases-gitlab`                  | Software       |    No     |          Yes          |     No      |       No        |
| `releases.forgejo`                 | `uptrakit-plugin-releases-forgejo`                 | Software       |    No     |          Yes          |     No      |       No        |
| `releases.docker`                  | `uptrakit-plugin-releases-docker`                  | Software       |    Yes    |          Yes          |     Yes     |       No        |
| `discovery.proxmox-helper-scripts` | `uptrakit-plugin-discovery-proxmox-helper-scripts` | Software       |    Yes    |          No           |     Yes     |       No        |
| `discovery.uptrakit-self-update`   | `uptrakit-plugin-discovery-uptrakit-self-update`   | Software       |    Yes    |          No           |     Yes     |       No        |
| `package-manager.apt`              | `uptrakit-plugin-package-manager-apt`              | Software       |    Yes    |          No           |     Yes     |       No        |
| `package-manager.homebrew`         | `uptrakit-plugin-package-manager-homebrew`         | Software       |    Yes    |          No           |     Yes     |       No        |
| `package-manager.dnf`              | `uptrakit-plugin-package-manager-dnf`              | Software       |    Yes    |          No           |     Yes     |       No        |
| `package-manager.npm`              | `uptrakit-plugin-package-manager-npm`              | Software       |    Yes    |          No           |     Yes     |       No        |
| `package-manager.mas`              | `uptrakit-plugin-package-manager-mas`              | Software       |    Yes    |          No           |     Yes     |       No        |
| `package-manager.pacman`           | `uptrakit-plugin-package-manager-pacman`           | Software       |    Yes    |          No           |     Yes     |       No        |
| `package-manager.pkg`              | `uptrakit-plugin-package-manager-pkg`              | Software       |    Yes    |          No           |     Yes     |       No        |
| `package-manager.apk`              | `uptrakit-plugin-package-manager-apk`              | Software       |    Yes    |          No           |     Yes     |       No        |
| `package-manager.snap`             | `uptrakit-plugin-package-manager-snap`             | Software       |    Yes    |          No           |     Yes     |       No        |
| `package-manager.cargo`            | `uptrakit-plugin-package-manager-cargo`            | Software       |    Yes    |          Yes          |     Yes     |       No        |
| `package-manager.uv`               | `uptrakit-plugin-package-manager-uv`               | Software       |    Yes    |          Yes          |     Yes     |       No        |
| `package-manager.routeros`         | `uptrakit-package-manager-routeros`                | Software       |    Yes    |          No           |     Yes     |       No        |
| `package-manager.skills`           | `uptrakit-plugin-package-manager-skills`           | Software       |    Yes    |          Yes          |     Yes     |       No        |
| `generic.shell`                    | `uptrakit-plugin-generic-shell`                    | Software       |    No     |          No           |     No      |       No        |
| `hook.systemd`                     | `uptrakit-plugin-hook-systemd`                     | Hook           |    No     |          No           |     No      |       Yes       |
| `hook.shell`                       | `uptrakit-plugin-hook-shell`                       | Hook           |    No     |          No           |     No      |       Yes       |
| `infrastructure.proxmox`           | `uptrakit-plugin-infrastructure-proxmox`           | Infrastructure |    No     |          No           |     No      |       No        |
| `webhook`                          | `uptrakit-notification-plugin-webhook`             | Notification   |    No     |          No           |     No      |       No        |
| `telegram`                         | `uptrakit-notification-plugin-telegram`            | Notification   |    No     |          No           |     No      |       No        |
| `email`                            | `uptrakit-notification-plugin-email`               | Notification   |    No     |          No           |     No      |       No        |
| `enhancement.dashboard-icons`      | `uptrakit-plugin-enhancement-dashboard-icons`      | Enhancement    |    No     |          No           |     No      |       No        |

Column meanings:

- **Discovery** -- the plugin declares the `Discoverer` role (`roles: [Discoverer, ...]` in `declare_plugin!`).
- **Controller-side fetch** -- the plugin declares `PluginCapability::ControllerSideFetchReleases`.
- **Host compat** -- the plugin overrides `Discoverer::detect_host_compatibility` instead of inheriting the
  default `Ok(HostCompatibility::Compatible)`. `releases.docker`'s override is `#[cfg(feature = "daemon")]`-gated.
- **Lifecycle hooks** -- the plugin's family is `PluginFamily::Hook`.
- **Family** -- the `PluginFamily` variant declared in `declare_plugin!`.

**Shell plugin** (`uptrakit-plugin-generic-shell`): agent-side plugin with two independently-optional
shell commands. `version_command` detects the installed version (first non-empty trimmed stdout
line). `update_command` executes an update. Both commands support `{package_identifier}`,
`{version}`, and `{tag}` placeholders (shell-escaped). At least one field must be set.
The Shell plugin has **no** `ControllerSideFetchReleases` capability -- all operations run
agent-side.

## Future Roadmap

- **Compatibility detection results surfaced in UI** -- display per-host plugin compatibility in the
  Hosts and Software dashboards.
- **RebootRequired event system** -- post-update events (e.g. detecting
  `/var/run/reboot-required` via a shell hook plugin) surfaced as controller-side notifications or
  Home Assistant entities.
- **Non-POSIX host runtimes** -- `construct_host_runtime()` dispatches on `OsFamily` to create
  runtime implementations for non-POSIX platforms (e.g., RouterOS).
- **Pre-update hook abort propagation** -- surface abort reasons in the update history UI.
- ~~**"Run arbitrary commands" plugin type**~~ -- completed. The `generic.shell` plugin provides
  agent-side version detection and update execution via user-supplied shell commands.
- ~~**Formal multi-plugin-config-synthesis protocol**~~ -- completed. Plugins emit structured
  `DiscoveryTarget` values via `DiscoveredSoftware.targets`.
- ~~**Update lifecycle hooks as standalone plugins**~~ -- completed. The `hook.systemd` and
  `hook.shell` plugins replace the old embedded hook system.
- ~~**Unified descriptor model**~~ -- completed. All plugin families (software, hook, notification,
  infrastructure, enhancement) use the same `declare_plugin!` macro and `PluginDescriptor` struct.
- ~~**Focused PluginOps traits**~~ -- completed. The monolithic `PluginOps` god trait is split into
  five focused traits.

## Related Documentation

- [Plugin Guidelines](plugin-guidelines.md) -- detailed plugin development conventions, patterns,
  and testing guidance.
- [Host Runtime](host-runtime.md) -- `HostRuntime` trait, `PosixHostRuntime`,
  `ControllerRuntime`, and runtime selection.
- [Command Executor](command-executor.md) -- `CommandExecutor` trait, `CommandSpec`, and
  `LocalCommandExecutor` / `PosixSshCommandExecutor`.
- [Update Lifecycle Plugins](update-hooks.md) -- systemd and shell hook plugins for pre/post-update
  hooks.
- [Autodiscovery](../end-user/autodiscovery.md) -- end-user discovery workflow and ignore rules.
- [API: Autodiscovery](../api/autodiscovery.md) -- REST endpoints and PHS config synthesis.
- [Software Item Entity](../architecture/software-item-entity.md) -- data model for software items,
  host assignments, and plugin configs.
