# Feature Flags

This document catalogs the Cargo feature flags exposed by the controller and web-api crates,
their defaults, and what each one enables.

## Controller Feature Flags

`uptrakit-controller` has two flavor meta-features. The default is the full
flavor.

### Controller flavors

| Meta-feature   | Enables                                                                                                                                        |
| -------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `lean`         | `embedded-frontend`, `db-sqlite`, `oidc`, `zeroconf`, `interactive`, `notifications-all`, `reset-data`, `dashboard-icons`, `mcp`, `plugin-ops` |
| `embedded-all` | `embedded-scheduler`, `embedded-mqtt`, `embedded-agent`, `embedded-ssh-agent`                                                                  |
| `default`      | `lean` and `embedded-all`                                                                                                                      |

The two build forms are:

```sh
cargo build -p uptrakit-controller --features db-all,nats                                 # full
cargo build -p uptrakit-controller --no-default-features --features lean,db-all,nats      # lean
```

`lean` is a flavor selector, not a `<category>-all` rollup.

### Controller features

The ten features that `lean` enables are declared on
`uptrakit-controller-runtime`, not on `uptrakit-controller`. Select `lean` to
enable them. `db-all` also enables `db-sqlite`. You cannot pass them by name:
`cargo build -p uptrakit-controller --features oidc` fails.
`uptrakit-controller` declares the other features in the table below.

**Yes** in the Default column means that the default build has the feature on.
The Part of column names the flavor meta-feature that turns it on.

The sections below give the `uptrakit-controller-runtime` feature chains.

| Feature                  | Default | Part of                              |
| ------------------------ | ------- | ------------------------------------ |
| `db-sqlite`              | Yes     | `lean`                               |
| `db-postgres`            | No      | —                                    |
| `db-all`                 | No      | —                                    |
| `oidc`                   | Yes     | `lean`                               |
| `embedded-scheduler`     | Yes     | `embedded-all`                       |
| `embedded-mqtt`          | Yes     | `embedded-all`                       |
| `embedded-agent`         | Yes     | `embedded-all`                       |
| `embedded-ssh-agent`     | Yes     | `embedded-all`                       |
| `nats`                   | No      | —                                    |
| `journald`               | No      | —                                    |
| `swagger-ui`             | No      | —                                    |
| `embedded-frontend`      | Yes     | `lean`                               |
| `notifications-all`      | Yes     | `lean`                               |
| `notifications-telegram` | Yes     | `lean` (through `notifications-all`) |
| `notifications-email`    | Yes     | `lean` (through `notifications-all`) |
| `interactive`            | Yes     | `lean`                               |
| `zeroconf`               | Yes     | `lean`                               |
| `dashboard-icons`        | Yes     | `lean`                               |
| `reset-data`             | Yes     | `lean`                               |
| `mcp`                    | Yes     | `lean`                               |
| `plugin-ops`             | Yes     | `lean`                               |
| `test-utils`             | No      | —                                    |

### `db-sqlite`

SQLite backend.

### `db-postgres`

PostgreSQL backend.

### `db-all`

All database backends (SQLite + PostgreSQL).

### `oidc`

OpenID Connect authentication support. Disabling removes the `openidconnect`
crate and all OIDC routes/stores, significantly reducing compile-time
dependencies. Propagates to `uptrakit-web-api/oidc` and
`uptrakit-scheduler-runtime?/oidc`.

### `embedded-scheduler`

Embeds the scheduler engine in the controller process via
`EmbeddedServiceHost::add()`. Uses `CoexistencePolicy::YieldAlways` to defer
external tasks when an external scheduler connects. Internal tasks (CRL renewal,
CA rotation, service cert check) always run. The yield check queries
`EmbeddedServiceNotifier::is_capability_yielded(Scheduler)`. Adds the
`uptrakit-scheduler-runtime` and `uptrakit-service-platform` dependencies.

### `embedded-agent`

Embeds a local agent in the controller process via `EmbeddedServiceHost::add()` for single-tenant
deployments. Manages the controller host (software discovery, version checks, updates). Uses
`CoexistencePolicy::YieldAlways` with a custom `yield_check` that yields only when an external
agent reports the same `machine_id`. Provisioned as a tenant service (not system) under
`AppState.default_tenant_id`. Reuses all business logic from `uptrakit-agent-core`. Propagates the
`interactive` feature as `uptrakit-agent-runtime?/interactive`. Freeze file at
`<state_dir>/embedded-agent/update-freeze`. Rate limits updates to a 5-second cooldown.

### `embedded-ssh-agent`

Embeds the SSH-backed agent in the controller process via `EmbeddedServiceHost::add()` for
single-tenant deployments that manage remote hosts over SSH. Uses
`CoexistencePolicy::YieldOnSameAppName` — yields when an external `uptrakit-agent-ssh` connects.
Provisioned as a tenant service under `AppState.default_tenant_id`. Reuses all business logic from
the `uptrakit-agent-ssh-runtime` library crate; the controller dispatches via
`uptrakit_service_sdk::run_embedded_service<AgentSshHandler>`. Uses the controller's shared
database; SSH migrations are contributed at startup through `AgentSshHandler::service_migrations()`.
Ephemeral ECIES P-256 keypair for surface parameter decryption (via
`uptrakit_service_sdk::generate_p256_keypair_for_ecies`). Propagates `interactive` as
`uptrakit-agent-ssh-runtime?/interactive` and `reset-data` as
`uptrakit-agent-ssh-runtime?/reset-data`. Freeze file at
`<state_dir>/embedded-ssh-agent/update-freeze`. Rate limits updates to a 5-second cooldown.

### `nats`

Enables NATS JetStream transport for cross-controller messaging. Propagates to
`uptrakit-web-api/nats`.

### `swagger-ui`

Swagger UI at `/swagger-ui`.

### `embedded-frontend`

Embeds the SvelteKit frontend build into the binary via `rust-embed`. A release
build requires `frontend/build/` at compile time. See [Embedded
Frontend](embedded-frontend.md).

### `notifications-all`

Enables all optional notification plugins. It expands to these features:

- `notifications-telegram`
- `notifications-email`
- `uptrakit-web-api/notifications-all`
- `uptrakit-plugin-infrastructure-registry/notifications-webhook`

### `notifications-telegram`

Telegram notification plugin (enabled transitively via `notifications-all`).
Propagates to `uptrakit-web-api/notifications-telegram` and
`uptrakit-plugin-infrastructure-registry/notifications-telegram`.

### `notifications-email`

Email notification plugin via SMTP (enabled transitively via
`notifications-all`). Propagates to `uptrakit-web-api/notifications-email` and
`uptrakit-plugin-infrastructure-registry/notifications-email`.

### `interactive` (controller)

Interactive (PTY-based) update sessions with stdin forwarding. Propagates to
`uptrakit-web-api/interactive`, `uptrakit-agent-runtime?/interactive` and
`uptrakit-agent-ssh-runtime?/interactive`. Adds the interactive WebSocket
endpoint and `InteractiveSessionRegistry`. See [Interactive
Updates](interactive-updates.md).

### `zeroconf`

mDNS/DNS-SD zero-configuration advertising. Enables the `--zeroconf` CLI flag and the advertiser
module. Uses the `mdns-sd` crate. See [Zeroconf Discovery](zeroconf-discovery.md).

### `dashboard-icons`

Dashboard Icons enhancement plugin. Automatically assigns icon URLs to software items from the
[Dashboard Icons](https://github.com/homarr-labs/dashboard-icons) project. Propagates to
`uptrakit-web-api/dashboard-icons` + `uptrakit-plugin-infrastructure-registry/dashboard-icons`.
Uses tenant-scoped plugin type settings on `enhancement.dashboard-icons`; `enabled` defaults to
`true` when unset. See [Dashboard Icons](dashboard-icons.md).

### `reset-data` (controller)

Destructive data reset endpoint (`POST /api/v1/settings/reset-data`). Propagates
to `uptrakit-web-api/reset-data` and `uptrakit-agent-ssh-runtime?/reset-data`.
Requires the `system.settings:manage` action (`CanManageSystemSettings`) and
`confirm: "RESET"` in the request body. Broadcasts `ResetData` to connected
services after clearing tenant data.

## Web-API Feature Flags

| Feature       | Default |
| ------------- | ------- |
| `oidc`        | Yes     |
| `swagger-ui`  | No      |
| `db-sqlite`   | No      |
| `db-postgres` | No      |
| `db-all`      | No      |
| `interactive` | No      |
| `reset-data`  | No      |

### `oidc` (web-api)

OpenID Connect authentication. Propagates to `uptrakit-web-api-auth/oidc` and
`uptrakit-web-api-queries/oidc`. Gates the `openidconnect` dependency and all
OIDC-specific modules (`oidc_auth`, `oidc_providers`, `oidc_state`), routes,
OpenAPI schemas, rate limit entries, and `AppState` stores. Non-OIDC types
(`AuthMethod::Oidc`, `require_token_for_oidc`, OIDC DB entities) remain
unconditional. Bulk pending-flow purge
(`uptrakit-web-api-queries::queries::oidc_providers::purge_all_pending_flows_in_tx`)
is also unconditional: the ungated MCP-OAuth settings route
(`routes/settings_oauth.rs`) calls it on a canonical-host change, regardless of
whether `oidc` is enabled.

### `swagger-ui` (web-api)

Swagger UI at `/swagger-ui`.

### `db-sqlite` (web-api)

SQLite backend. Propagates to `uptrakit-web-api-queries/db-sqlite`.

### `db-postgres` (web-api)

PostgreSQL backend. Propagates to `uptrakit-web-api-queries/db-postgres`.

### `db-all` (web-api)

All database backends (SQLite + PostgreSQL). Expands to `db-sqlite` and
`db-postgres`.

### `interactive` (web-api)

Interactive update WebSocket endpoint
(`/api/v1/update-history/{id}/interactive`), `InteractiveSessionRegistry`. No
additional dependencies.

### `reset-data` (web-api)

Registers the `POST /api/v1/settings/reset-data` route and the transactional data-reset query
logic. No additional dependencies.

## Cross-References

- [Coding Standards § Feature Flags](coding-standards.md#feature-flags) — the additive-only rule:
  feature flags must never subtract functionality via `#[cfg(not(feature = "X"))]`; use `cfg!()`
  in expression position instead.
- [Coding Standards § Contribution Monotonicity](coding-standards.md#contribution-monotonicity) — descriptor
  contributions are additionally feature-_monotonic_: a feature may only add plugin contributions, never suppress
  them. See [ADR-0032](../adr/0032-plugin-contribution-monotonicity.md).
