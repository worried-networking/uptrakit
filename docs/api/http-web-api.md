# HTTP Web API

The controller exposes a REST API under `/api/v1/`. Most endpoints are authenticated with JWT access tokens and permission checks.

## Typed API Client

The `uptrakit-openapi-client` crate provides a typed HTTP client for all API endpoints listed below. The CLI uses
this client exclusively. See [OpenAPI Client](../development/openapi-client.md) for usage details.

Types are imported via `uptrakit_openapi_client::types::*` (re-exported from `uptrakit-web-api-types`).

## Common Patterns

- Responses use JSON envelopes with standard pagination (`limit`, `offset`, `total`).
- All entity ID fields in response types are `Uuid`, not `String`. The only exception is `SystemAlert::id`, which uses
  hardcoded string identifiers. This ensures UUID validation at the serialization boundary.
- Rate limiting applies per-IP via the `api_rate_limits` table (see `crates/ui/web-api-auth/src/auth/rate_limit.rs`). Rate limited endpoints return `429`
  with a message describing the limit window.
- Route handlers enforce authorization via typed Axum extractors. All route families (`CanReadHosts`, and the rest of
  `crates/ui/web-api/src/middleware/action.rs`) declare a native `oauth2`/`developer_token` OpenAPI security
  requirement backed by an `AccessEngine` action-string grant. The legacy per-permission extractor-macro model has been
  fully replaced. See [Authentication and Authorization](../security/auth-and-authorization.md) for the full
  authorization model.

## Error Response Shape

All error responses from domain-logic handlers use the following JSON shape:

```json
{ "error": "Human-readable message.", "code": "domain.variant_name" }
```

The `code` field is a stable, machine-readable string (dot-separated, snake_case) that uniquely identifies
the error variant. API clients should match on `code` for programmatic error handling and display `error`
to end users. The mapping from domain error variants to HTTP status codes and codes is defined exhaustively
in `crates/ui/web-api/src/api_error/mappings.rs` and documented in
`crates/ui/web-api/src/api_error/MAPPING_REVIEW.md`.

5xx responses always return a generic `error` message regardless of the underlying cause; the internal detail
is logged server-side only.

## Health and Readiness Endpoints

Two unauthenticated probe endpoints are available on both the main HTTPS router and the
PKI HTTP router:

- `GET /healthz` — Liveness probe. Returns `200 OK` with body `ok`. No dependency checks.
- `GET /readyz` — Readiness probe. Checks database connectivity and CA bundle availability.
  Returns `200` when all checks pass, `503 Service Unavailable` when any check fails.

### `/readyz` response format

```json
{
  "status": "ready",
  "checks": {
    "database": "ok",
    "ca": "ok"
  }
}
```

When a check fails, its value is `"unavailable"` and `status` becomes `"unavailable"`.

### Key files

| File                                     | Purpose                            |
| ---------------------------------------- | ---------------------------------- |
| `crates/ui/web-api/src/routes/health.rs` | `healthz` and `readyz` handlers    |
| `crates/ui/web-api/src/router.rs`        | Route registration on both routers |

## Authentication Endpoints

- `POST /api/v1/oauth/device_authorization`: start a device authorization flow (RFC 8628 §3.1). Returns `device_code`,
  `user_code`, `verification_uri`, `verification_uri_complete`, `expires_in`, `interval`.
- `POST /api/v1/oauth/token`: RFC 6749 §5 token endpoint; supports `grant_type=urn:ietf:params:oauth:grant-type:device_code`
  (RFC 8628 §3.4). Success returns `access_token`/`token_type: "Bearer"`; failure returns HTTP 400 with `{"error": "<code>"}`.
  Pending returns `{"error": "authorization_pending"}`; slow-down returns `{"error": "slow_down"}`.
- `GET /.well-known/oauth-authorization-server`: RFC 8414 authorization server metadata.
- `POST /api/v1/auth/device/deny`: Operator-driven denial of a pending device flow. Requires Bearer token.
- `GET /api/v1/auth/device/lookup`: Look up a pending device flow by user code. Requires Bearer token.
- `POST /api/v1/auth/token`: exchange credentials for tokens (when allowed).

Access tokens are short-lived, refresh tokens rotate on each use, and logout adds entries to the in-memory `TokenDenylist`.

## OAuth Client and Consent Management

Operator endpoints (require the `settings.auth:manage` action; 404 when MCP OAuth is disabled):

- `GET /api/oauth/clients`: paginated list of registered OAuth clients, newest first.
- `POST /api/oauth/clients`: manually register a client (RFC 7591 request shape). Distinct from RFC 7591 dynamic
  registration at `POST /oauth/register`, which is a protocol endpoint discovered via RFC 8414 metadata and is not
  part of the product API. Returns the one-time `registration_access_token`.
- `DELETE /api/oauth/clients/{client_id}`: revoke a client; cascades to its consents and refresh tokens.
- `POST /api/oauth/clients/{client_id}/trust`: promote a client to trusted.

End-user endpoints (authenticated only — each user manages their own consents):

- `GET /api/oauth/consents`: the caller's active consents, newest-granted first, enriched with `client_name`.
- `DELETE /api/oauth/consents/{id}`: revoke one of the caller's consents (cross-user attempts return 403).

## Settings Endpoints

- GET/PUT `/api/v1/settings/network`
- GET/PUT `/api/v1/settings/mqtt`, `/api/v1/settings/mqtt/{id}`
- GET/PUT `/api/v1/settings/access` — combined registration + authentication settings (as of `1e515ec0d`).
- GET/PUT `/api/v1/settings/service-certificates`
- _(SMTP settings are managed via email plugin shared surface actions, not REST endpoints)_
- GET/PUT `/api/v1/global-settings/nats` _(feature: `nats`)_ — NATS server URL (requires the `system.settings:manage` action).
  The URL is stored encrypted at rest. The response returns the masked URL with password replaced by `***`.
  Changes take effect after a controller restart (hot-reload not supported). See
  [Settings Runtime — NATS settings](settings-runtime.md#nats-settings-feature-nats) for full details.
- POST `/api/v1/settings/reset-data` _(feature: `reset-data`)_ — destructive reset of all tenant-scoped
  data (requires the `system.settings:manage` action). See [Reset Data](#reset-data) below.

Settings persist in the `settings` table and are reconciled with CLI arguments following priority rules defined in
[docs/api/settings-runtime.md](settings-runtime.md). Runtime changes propagate immediately via a `tokio::sync::watch` channel (`SettingsSnapshot`).

## Services and Software Items

- `GET /api/v1/services`: list services with optional capability/status filters.
- `GET /api/v1/services/{id}`: get a single service by UUID.
- `PUT /api/v1/services/{id}`: update a service's configurable settings. See details below.
- `POST /api/v1/services/{id}/approve`: approve a pending service.
- `POST /api/v1/services/{id}/reject`: reject a pending service.
- `DELETE /api/v1/services/{id}`: deactivate (soft-delete) a service.
- `POST /api/v1/services/{target_id}/merge`: merge a source into a target.
- `POST /api/v1/services/{id}/update-freeze`: enable or disable the update freeze on a connected
  service. Requires the `services:update` action. The freeze file blocks `ExecuteUpdate` and
  `ExecuteBatchUpdate` messages on the agent side, providing an emergency stop against
  RCE via a compromised controller without terminating the WebSocket connection.
- `/api/v1/enrollment-tokens`: CRUD endpoints for enrollment tokens (create, list, get, revoke).
  See [Enrollment Tokens API](enrollment-tokens.md) for full details.
- `/api/v1/software-items`: CRUD endpoints for software items. A software item is a named catalog
  entry; plugin configs and package identifiers live on role-specific plugin assignments
  (`host_software_item_plugins`), not on the item itself. Create (`POST`) and update (`PATCH`)
  accept an optional `icon_url` field (HTTPS only, max 2048 chars) to associate an icon/logo image
  with the item. Send `null` to clear an existing icon URL.
  The `GET /api/v1/software-items` list endpoint accepts the following optional query parameters:
  - `featured` (bool): filter by featured status (`true` = featured only, `false` = unfeatured only).
  - `host_id` (UUID): only return items assigned to the given host.
  - `updatable` (bool): `true` = only items where at least one active host has an update available
    (`installed_version != latest_version`, both non-null); `false` = only items where no active
    host has an update available. The filter is applied at the database layer so pagination totals
    are accurate.
- `POST /api/v1/software-items/{id}/hosts`: assign a software item to one or more hosts. Each host
  assignment carries a list of role-specific plugin assignments (`plugins: Vec<HostPluginRoleAssignment>`),
  where each role entry specifies the `role`, `plugin_type`, optional `plugin_config_id` (or inline `plugin_config`),
  `package_identifier`, optional `config`, and `execution_site`. Requires the `software:update` action.
- `PUT /api/v1/software-items/{id}/hosts/{host_id}`: update a specific role assignment for a host --
  change the plugin type, plugin config, package identifier, per-assignment config, or execution site. The request body
  includes `role` to identify which role to update. Requires the `software:update` action.
- `DELETE /api/v1/software-items/{id}/hosts/{host_id}[?ignore=true]`: remove a host assignment.
  Pass `?ignore=true` to also create a software ignore rule for the software item's
  name. Requires the `software:update` action.
- `/api/v1/update-history`: read-only history with filters by host, software item, or status.
- `POST /api/v1/hosts/{id}/discover`: trigger software discovery on a specific host. Requires the `checks:trigger` action.
- `POST /api/v1/plugin-configs/{id}/discover`: trigger discovery for a specific plugin config. Requires the `checks:trigger` action.
- `POST /api/v1/plugin-configs/test`: test a plugin configuration without saving it (dry-run). Requires
  the `plugin-configs:trigger` action. See [Plugin Config Test Endpoint](#plugin-config-test-endpoint) below.

`PluginConfigResponse` includes a `capabilities: Vec<String>` field listing the snake_case capability strings
declared by the plugin type (e.g. `["discover_local_software"]`). Clients should use this field to determine
which actions are valid for a given config — for example, only showing a **Discover** button
when `"discover_local_software"` is present, or a **Test** button when `"config_test"` is present.
Discovery-capable plugin types are `releases.docker`, `package-manager.homebrew`, `package-manager.apt`, and
`discovery.proxmox-helper-scripts`; all 17 built-in plugin types declare the `config_test` capability.

- `/api/v1/software-ignores`: CRUD for permanent suppression rules. See [Autodiscovery API](autodiscovery.md) for full details.
- `/api/v1/discovery-allowlist`: tenant-wide list of plugin types permitted to run during host
  discovery. `GET` requires the `software:read` action; `POST`/`DELETE` require `software:update`.
- `/api/v1/hosts/{id}/discovery-allowlist`: per-host override of the tenant-wide allowlist.
  Same action requirements. When a host has its own entries the tenant-wide list is ignored
  entirely for that host. When neither list has entries all discovery-capable plugins run (default).
  See [Discovery Allowlist API](discovery-allowlist.md) for full details.
- `/api/v1/plugin-type-settings`: tenant-level per-plugin-type settings (discovery preferences, behavioral
  defaults). `GET` requires `settings:read` or `system.settings:manage`; `PUT`/`DELETE` require
  `system.settings:manage`.
  - `GET /api/v1/plugin-type-settings` -- list all plugin types with active type settings for the tenant.
  - `GET /api/v1/plugin-type-settings/:plugin_type` -- get the current type settings for a specific plugin type.
    Returns `404` if no settings exist for the plugin type.
  - `PUT /api/v1/plugin-type-settings/:plugin_type` -- upsert type settings (create or update). Request body
    is a JSON object with the type-specific settings fields. Validates against the plugin type's
    `type_settings_form_schema()`.
  - `DELETE /api/v1/plugin-type-settings/:plugin_type` -- reset to built-in defaults (deletes the
    tenant-level override row).

`ServiceResponse` includes an optional `ping_interval_seconds` field (`Option<u32>`) that reports the per-service
ping interval override. When `null`, the service uses its profile default (15 s for `UpdateTracker`/MQTT, 60 s for
`Scheduler`, 300 s for `Agent`/`Unknown`).

`ServiceResponse` uses `capabilities: Vec<String>` and `service_label: String` instead of the former `service_type`
field. The `service_label` is a human-readable display name derived from the service's capability set via
`ServiceProfile` (e.g. "Agent", "SSH Agent", "Scheduler", "Update Tracker", "Unknown").

### `PUT /api/v1/services/{id}`

Update a service's configurable settings. Requires the `services:update` action.

**Path parameters**: `id` -- service UUID.

**Request body** (`UpdateServiceRequest`):

```json
{
  "ping_interval_seconds": 60
}
```

- `ping_interval_seconds`: optional `u32`. Omit the field (or set to `null`) to keep the current value. Set to `0`
  to clear the override and revert to the service-profile default. Set to a positive value to override the default ping
  interval in seconds.

**Response** (`200`): `ServiceResponse`

```json
{
  "id": "019...",
  "capabilities": ["software_discovery", "update_hooks", "graceful_shutdown"],
  "service_label": "Agent",
  "hostname": "host-1.local",
  "friendly_name": "My Agent",
  "ip_address": "10.0.0.1",
  "status": "approved",
  "client_version": "1.2.3",
  "last_seen_at": "2026-02-15T12:00:00Z",
  "created_at": "2026-01-01T00:00:00Z",
  "updated_at": "2026-02-15T12:00:00Z",
  "ping_interval_seconds": 60
}
```

**Error responses**:

- `404` -- service not found.

### Response types

Types are defined in `crates/shared/web-api-types/src/services.rs`:

| Type                   | Fields                                                                                                                                                                                                                                |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `UpdateServiceRequest` | `ping_interval_seconds` (`Option<u32>`)                                                                                                                                                                                               |
| `ServiceResponse`      | `id`, `capabilities`, `service_label`, `hostname`, `friendly_name`, `is_embedded`, `ip_address`, `status`, `client_version`, `last_seen_at`, `created_at`, `updated_at`, `ping_interval_seconds`, `cert_lifetime_hours`, `yielded_to` |

### Key files

| File                                          | Purpose                          |
| --------------------------------------------- | -------------------------------- |
| `crates/ui/web-api/src/routes/services.rs`    | Route handler (`update_service`) |
| `crates/shared/web-api-types/src/services.rs` | Request/response types           |

## Reset Data

`POST /api/v1/settings/reset-data` _(feature: `reset-data`)_ -- irreversibly deletes all tenant-scoped data
including hosts, software items, plugin configs, host tags, update history, update batches, notification
channels/rules/logs, discovery allowlists, proxmox host mappings, software ignore rules, and plugin type
settings. The operation runs in a single database transaction. After the database is cleared, the controller
broadcasts `ControllerMessage::ResetData` to all connected services with the `ResetData` capability (e.g. SSH
agents clear their local host list and Proxmox state) and emits a `DataReset` admin SSE event.

**Action**: `system.settings:manage`.

**Request body**:

```json
{
  "confirm": "RESET"
}
```

The `confirm` field must be exactly `"RESET"` (case-sensitive). Any other value returns `400`.

**Response** (`200`):

```json
{
  "deleted": {
    "hosts": 5,
    "software_items": 10,
    "plugin_configs": 3,
    "host_tags": 2,
    "update_history": 100,
    "update_batches": 4
  }
}
```

**Feature gate**: the endpoint is only compiled when the `reset-data` Cargo
feature is enabled on `uptrakit-web-api`. The `lean` feature of
`uptrakit-controller` turns it on, and the default build includes `lean`.

| File                                                  | Purpose                                      |
| ----------------------------------------------------- | -------------------------------------------- |
| `crates/ui/web-api/src/routes/settings_reset.rs`      | Route handler                                |
| `crates/ui/web-api-queries/src/queries/reset_data.rs` | Query logic (FK-safe transactional deletion) |
| `crates/shared/web-api-types/src/settings_reset.rs`   | Request/response types                       |

## Multi-Tenancy

- Tenant-aware tables store `tenant_id` (e.g., `services`, `hosts`, `plugin_configs`, `plugin_type_settings`, `software_items`, `settings`, `mqtt_clients`).
- `TenantContext` middleware extracts `X-Tenant-Id` from the request or falls back to the default tenant (`AppState.default_tenant_id`).
- Global tables like `users`, `roles`, `access_grants`, `user_roles`, `api_tokens`, and `pending_*`
  remain unscoped.

## Update Output Streaming (SSE)

`GET /api/v1/update-history/{id}/output/stream` — Server-Sent Events (SSE) endpoint for real-time update
output streaming. Requires the `software:read` action (same as the update history endpoints). Supports
both session cookie and API token (Bearer) authentication.

This endpoint is a standard HTTP streaming endpoint using the `text/event-stream` content type — it is
**not** part of the WebSocket wire protocol between services and the controller.

### Request

```http
GET /api/v1/update-history/{id}/output/stream HTTP/1.1
Accept: text/event-stream
Authorization: Bearer <token>
```

### Event format

Two event types are emitted:

**`output`** — a single line of update output:

```text
event: output
data: {"id":"<uuid>","text":"Installing package...\n","stream":"stdout","timestamp":"2026-02-27T12:00:00Z","seq":0}
```

**`completed`** — the update has finished (stream ends after this event):

```text
event: completed
data: {"status":"completed","error":null}
```

### Behavior

1. Subscribes to the in-process broadcast channel **before** loading stored lines (avoids gaps).
2. Replays all existing `update_output_line` rows from the database (ordered by creation time).
3. If the update is already completed/failed: replays stored output, sends a `completed` event, and closes.
4. If the update is in-progress: replays stored output, then streams new lines in real time.
5. Sequence-based deduplication prevents replayed lines from being sent twice.
6. A 15-second keep-alive comment (`: keep-alive`) prevents proxies from closing idle connections.

### Response types

Types are defined in `crates/shared/web-api-types/src/update_history.rs`:

| Type                 | Fields                                                                                     |
| -------------------- | ------------------------------------------------------------------------------------------ |
| `OutputLineSSE`      | `id` (Uuid), `text` (String), `stream` (String), `timestamp` (OffsetDateTime), `seq` (u64) |
| `UpdateCompletedSSE` | `status` (String), `error` (Option&lt;String&gt;)                                          |

### Key files

| File                                                 | Purpose                                                   |
| ---------------------------------------------------- | --------------------------------------------------------- |
| `crates/ui/web-api/src/routes/update_history.rs`     | SSE handler (`stream_update_output`)                      |
| `crates/ui/web-api/src/update_output_broadcaster.rs` | In-process broadcast registry (`UpdateOutputBroadcaster`) |
| `crates/shared/web-api-types/src/update_history.rs`  | SSE event types (`OutputLineSSE`, `UpdateCompletedSSE`)   |

## Interactive Update WebSocket

`GET /api/v1/update-history/{id}/interactive` — WebSocket endpoint for bidirectional terminal I/O
with an interactive update session. Gates on the `updates:trigger` action, enforced through
`AccessEngine`; a denial is a plain HTTP `403 Forbidden` returned before the WebSocket upgrade. Only
available when the controller is compiled with the `interactive` feature.

This endpoint provides the same output streaming as the SSE endpoint above, plus the ability to
send stdin data and signals to the update process. See [Interactive Updates API](interactive-updates.md)
for the full protocol reference.

### Key files

| File                                             | Purpose                        |
| ------------------------------------------------ | ------------------------------ |
| `crates/ui/web-api/src/routes/interactive_ws.rs` | WebSocket endpoint handler     |
| `crates/ui/web-api/src/interactive_sessions.rs`  | Single-writer session registry |

## Batch Update Endpoints

Batch updates allow triggering multiple updates in a single request with controller-managed
sequential per-host dispatch. Updates within a batch are dispatched one at a time per host;
after one completes (or fails), the next is dispatched.

### `POST /api/v1/hosts/{host_id}/batch-update`

Trigger a host-wide batch update for all outdated software items on a host. Requires the `updates:trigger` action.

**Request body** (`HostBatchUpdateRequest`):

```json
{
  "category_filter": "security",
  "exclude_item_ids": ["<uuid>"]
}
```

- `category_filter`: optional. Only include items with this update category (e.g. `security`). Omit for all outdated.
- `exclude_item_ids`: optional. Exclude these software item UUIDs from the batch.

**Response** (`200`): `BatchUpdateResponse`

```json
{
  "batch_id": "019...",
  "total_created": 5,
  "updates": [
    {
      "update_history_id": "019...",
      "software_item_id": "019...",
      "software_item_name": "nginx",
      "host_id": "019...",
      "host_name": "web-01",
      "to_version": "1.27.0",
      "trigger_status": "pending"
    }
  ],
  "skipped": [
    {
      "software_item_id": "019...",
      "software_item_name": "redis",
      "host_id": "019...",
      "host_name": "web-01",
      "reason": "update already in progress"
    }
  ]
}
```

If no eligible items are found, returns `200` with `batch_id: null` and `total_created: 0`.

### `POST /api/v1/software-items/{id}/batch-update`

Trigger an item-wide batch update to roll out a software item version to hosts. Requires the `updates:trigger` action.

**Request body** (`ItemBatchUpdateRequest`):

```json
{
  "to_version": "3.0.0",
  "host_ids": ["<uuid>", "<uuid>"]
}
```

- `to_version`: required. Target version to update to.
- `host_ids`: optional. Limit to these host UUIDs. Omit to include all assigned hosts with outdated versions.

**Response** (`200`): `BatchUpdateResponse` (same format as above).

### `GET /api/v1/update-batches`

List update batches with optional filters and pagination. Requires the `software:read` action.

**Query parameters**: `status` (optional), `page`, `per_page`.

**Response** (`200`): `PaginatedResponse<UpdateBatchSummaryResponse>`

```json
{
  "items": [
    {
      "id": "019...",
      "batch_type": "host_update",
      "status": "completed",
      "total_count": 5,
      "completed_count": 5,
      "failed_count": 0,
      "pending_count": 0,
      "actor_type": "user",
      "actor_id": "019...",
      "created_at": "2026-03-01T12:00:00Z",
      "completed_at": "2026-03-01T12:05:00Z"
    }
  ],
  "total": 1,
  "page": 1,
  "per_page": 20,
  "total_pages": 1
}
```

### `GET /api/v1/update-batches/{id}`

Get a single update batch with per-item update details. Requires the `software:read` action.

**Response** (`200`): `UpdateBatchDetailResponse` (extends summary with `updates` array).

### Batch Progress Streaming (SSE)

`GET /api/v1/update-batches/{id}/stream` — Server-Sent Events endpoint for real-time batch
progress. Requires the `software:read` action. Same authentication as the update output SSE endpoint.

Three event types are emitted:

**`update`** — an individual update within the batch changed status:

```text
event: update
data: {"event":"update_completed","update_history_id":"<uuid>","software_item_name":"nginx","host_name":"web-01"}
```

**`progress`** — overall batch progress summary:

```text
event: progress
data: {"completed":3,"failed":0,"pending":2,"total":5}
```

**`batch_completed`** — the batch reached a terminal status (stream ends after this):

```text
event: batch_completed
data: {"status":"completed"}
```

### Response types

Types are defined in `crates/shared/web-api-types/src/update_batches.rs`:

| Type                         | Fields                                                                     |
| ---------------------------- | -------------------------------------------------------------------------- |
| `HostBatchUpdateRequest`     | `category_filter?`, `exclude_item_ids?`                                    |
| `ItemBatchUpdateRequest`     | `to_version`, `host_ids?`                                                  |
| `BatchUpdateResponse`        | `batch_id?`, `total_created`, `updates`, `skipped`                         |
| `UpdateBatchSummaryResponse` | `id`, `batch_type`, `status`, counts, `actor_type`, `actor_id`, timestamps |
| `UpdateBatchDetailResponse`  | Extends summary with `updates: Vec<UpdateBatchItemDetail>`                 |

### Key files

| File                                                      | Purpose                         |
| --------------------------------------------------------- | ------------------------------- |
| `crates/ui/web-api/src/routes/update_batches.rs`          | Route handlers and SSE endpoint |
| `crates/ui/web-api-queries/src/queries/update_batches.rs` | Batch query logic               |
| `crates/ui/web-api/src/batch_progress_broadcaster.rs`     | In-process broadcast registry   |
| `crates/shared/web-api-types/src/update_batches.rs`       | Request/response types          |
| `crates/shared/db/src/entity/update_batch.rs`             | SeaORM entity                   |

## Plugin Config Test Endpoint

`POST /api/v1/plugin-configs/test` -- test a plugin configuration without saving it. The endpoint
validates the config against the target plugin and, depending on the plugin type, either runs the
test on the controller (for release plugins with `ControllerSideFetchReleases`) or forwards it to
an agent via the wire protocol (for agent-side plugins). Requires the `plugin-configs:trigger` action.

The test is correlated via `ConfigTestProxy` (same request/response correlation pattern as `ExtensionProxy`).
For agent-side tests, the controller sends a `test_plugin_config` wire message to the agent owning the
specified host, waits for the `test_plugin_config_result` response, and returns it to the HTTP caller.

**Request body** (`TestPluginConfigRequest`):

```json
{
  "plugin_type": "generic.shell",
  "config": { "version_command": "nginx -v" },
  "host_id": "770e8400-e29b-41d4-a716-446655440001",
  "test_kind": "version_detection",
  "package_identifier": "nginx",
  "plugin_config_id": "550e8400-e29b-41d4-a716-446655440000"
}
```

| Field                | Type   | Required | Description                                                                                                                                                                                   |
| -------------------- | ------ | :------: | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `plugin_type`        | string |   Yes    | Plugin type to test (e.g. `"generic.shell"`, `"releases.github"`).                                                                                                                            |
| `config`             | object |   Yes    | Plugin configuration JSON to test.                                                                                                                                                            |
| `plugin_config_id`   | UUID   |    No    | Existing config ID. When provided, the saved config is loaded and `config` is shallow-merged on top (same merge semantics as the three-layer config model).                                   |
| `host_id`            | UUID   |    No    | Target host for agent-side tests. Required for plugins that run on the agent (Shell, APT, Homebrew, etc.). Not required for controller-side plugins (GitHub, GitLab, Forgejo, Docker, npm).   |
| `test_kind`          | string |    No    | What to test. Auto-detected from plugin capabilities when omitted. Values: `"version_detection"`, `"update_command_validation"`, `"pre_update_hook"`, `"post_update_hook"`, `"connectivity"`. |
| `package_identifier` | string |    No    | Package identifier for testing (e.g. `"nginx"`, `"owner/repo"`). Required for version detection tests.                                                                                        |

**Response** (`200`) (`TestPluginConfigResponse`):

```json
{
  "success": true,
  "test_kind": "version_detection",
  "output": "nginx version: nginx/1.24.0",
  "detected_version": "1.24.0",
  "duration_ms": 150
}
```

| Field              | Type    | Description                                                   |
| ------------------ | ------- | ------------------------------------------------------------- |
| `success`          | boolean | Whether the test passed.                                      |
| `test_kind`        | string  | The kind of test that was executed.                           |
| `output`           | string? | Command output or connectivity response (absent when empty).  |
| `error`            | string? | Error message when the test failed (absent on success).       |
| `detected_version` | string? | Detected version string (only for `version_detection` tests). |
| `duration_ms`      | integer | Test duration in milliseconds.                                |

**Error responses**:

- `400` -- invalid request (empty `plugin_type`, unknown `test_kind`, missing `host_id` for agent-side plugin).
- `404` -- `plugin_config_id` not found, or `host_id` not found / not connected.
- `408` -- agent did not respond within the timeout window.
- `502` -- agent disconnected before returning a result.

### Key files

| File                                                    | Purpose                                                                      |
| ------------------------------------------------------- | ---------------------------------------------------------------------------- |
| `crates/ui/web-api/src/routes/plugin_configs.rs`        | Route handler (`test_plugin_config`)                                         |
| `crates/ui/web-api/src/config_test_proxy.rs`            | Request/response correlation proxy                                           |
| `crates/shared/web-api-types/src/plugin_config_test.rs` | Request/response types                                                       |
| `crates/shared/wire/src/payloads.rs`                    | `TestPluginConfigPayload`, `TestPluginConfigResultPayload`, `ConfigTestKind` |

## Batch Action Endpoints

Batch actions allow performing the same operation on multiple entities in a single request.
Unlike batch updates (which create tracked update batches with progress streaming), batch
actions are simple multi-ID operations that return per-item success/failure results.

| Method | Path                                  | Supported actions                 | Action                                                                |
| ------ | ------------------------------------- | --------------------------------- | --------------------------------------------------------------------- |
| `POST` | `/api/v1/services/batch`              | `approve`, `reject`, `deactivate` | Per-action (e.g. `services:approve`, `services:delete`)               |
| `POST` | `/api/v1/system-services/batch`       | `approve`, `reject`, `deactivate` | Per-action (e.g. `system.services:approve`, `system.services:delete`) |
| `POST` | `/api/v1/hosts/batch`                 | `deactivate`                      | `hosts:delete`                                                        |
| `POST` | `/api/v1/software-items/batch`        | `delete`                          | `software:delete`                                                     |
| `POST` | `/api/v1/plugin-configs/batch`        | `delete`                          | `commands:manage`                                                     |
| `POST` | `/api/v1/autodiscovery/ignores/batch` | `delete`                          | `discovery.ignores:manage`                                            |
| `POST` | `/api/v1/host-tags/batch`             | `delete`                          | `hosts.tags:manage`                                                   |

See [Batch Actions API](batch-actions.md) for full request/response schema and error handling.

## Host Tag Endpoints

Host tags provide user-defined labels for organizing hosts within a tenant. See
[Host Tags API](host-tags.md) for the full endpoint reference with request/response examples.

- `GET /api/v1/host-tags` -- list tags with pagination and search (`?search=`). Requires the
  `hosts:read` action.
- `POST /api/v1/host-tags` -- create a tag. Requires the `hosts.tags:manage` action.
- `GET /api/v1/host-tags/{id}` -- get a single tag. Requires the `hosts:read` action.
- `PUT /api/v1/host-tags/{id}` -- update a tag. Requires the `hosts.tags:manage` action.
- `DELETE /api/v1/host-tags/{id}` -- soft-delete a tag. Requires the `hosts.tags:manage` action.
- `POST /api/v1/host-tags/batch` -- batch delete tags. Requires the `hosts.tags:manage` action.
- `PUT /api/v1/hosts/{id}/tags` -- set (replace-all) tags on a host. Requires the `hosts.tags:manage` action.

### Key files

| File                                                 | Purpose                |
| ---------------------------------------------------- | ---------------------- |
| `crates/ui/web-api/src/routes/host_tags.rs`          | Route handlers         |
| `crates/ui/web-api-queries/src/queries/host_tags.rs` | Query functions        |
| `crates/shared/web-api-types/src/host_tags.rs`       | Request/response types |
| `crates/shared/openapi-client/src/host_tags.rs`      | Typed API client       |

## User Management Endpoints

User and role management. User lifecycle endpoints require `users:manage`; role and
role-assignment endpoints require `access:manage`. See [User Management API](user-management.md)
and [Access Management API](access-management.md) for the full endpoint reference with
request/response examples.

- `GET /api/v1/users` -- list users with their assigned roles. Paginated.
- `GET /api/v1/users/{id}` -- get a single user with roles.
- `PUT /api/v1/users/{id}/roles` -- replace a user's role assignments. Requires `access:manage`.
- `PUT /api/v1/users/{id}/active` -- activate or deactivate a user.
- `GET /api/v1/permissions` -- removed with the legacy permission model; use `GET /api/v1/access/catalog` instead.
- `GET /api/v1/roles` -- list all roles for the active tenant plus the global built-ins.
  Requires `access:manage`.
- `GET /api/v1/roles/{id}` -- get a single role. Requires `access:manage`.
- `POST /api/v1/roles` -- create a tenant-scoped custom role. Requires `access:manage`.
- `PUT /api/v1/roles/{id}` -- rename/re-describe a custom role; built-ins are immutable.
  Requires `access:manage`.
- `DELETE /api/v1/roles/{id}` -- delete a custom role, cascading its grants and assignments.
  Requires `access:manage`.
- `POST /api/v1/access/grants` -- create an access grant for a user or role. Requires
  `access:manage`.
- `GET /api/v1/access/grants` -- list access grants, optionally filtered by subject. Requires
  `access:manage`.
- `GET /api/v1/access/grants/{id}` -- get a single access grant. Requires `access:manage`.
- `PUT /api/v1/access/grants/{id}` -- replace a grant's patterns and description. Requires
  `access:manage`.
- `DELETE /api/v1/access/grants/{id}` -- delete an access grant. Requires `access:manage`.
- `GET /api/v1/access/catalog` -- the authorization vocabulary as data: built-in actions,
  role bundles, and scope presets. Authenticated-but-ungoverned -- no grant required. Role
  bundles are advisory metadata; apply one to a user via `PUT /api/v1/users/{id}/roles`.

### Key files

| File                                       | Purpose                |
| ------------------------------------------ | ---------------------- |
| `crates/ui/web-api/src/routes/users.rs`    | Route handlers         |
| `crates/shared/web-api-types/src/users.rs` | Request/response types |
| `crates/shared/types/src/role_bundle.rs`   | `RoleBundle` enum      |

## System Services Endpoints

System services are tenant-agnostic infrastructure components (MQTT bridge, external scheduler).
They are stored in the `system_services` table and managed independently of tenant services.
See [System Services Architecture](../architecture/system-services.md) for the full design.

- `GET /api/v1/system-services`: list system services (requires the `system.services:read` action).
  Filterable by `?capability=update_tracking` or `?status=pending`. Paginated.
- `GET /api/v1/system-services/{id}`: get a single system service by UUID
  (requires the `system.services:read` action).
- `PUT /api/v1/system-services/{id}`: update configurable settings — `ping_interval_seconds` and
  `cert_lifetime_hours` (requires the `system.services:update` action). Same field semantics as
  `PUT /api/v1/services/{id}`: `0` clears the override, positive value sets it, omit to keep current.
- `POST /api/v1/system-services/{id}/approve`: approve a pending system service
  (requires the `system.services:approve` action).
- `POST /api/v1/system-services/{id}/reject`: reject a pending system service
  (requires the `system.services:reject` action).
- `DELETE /api/v1/system-services/{id}`: deactivate (soft-delete) a system service, revoke its
  certificates, and bump the CRL (requires the `system.services:delete` action). Returns `204 No Content`.

### System Enrollment Token Endpoints

System enrollment tokens allow infrastructure services to enroll with automatic approval instead of
waiting for manual operator review. They are global (not tenant-scoped), backend-generated,
Argon2id-hashed, and shown only once at creation — matching the security model of tenant enrollment
tokens. All endpoints require the `system.settings:manage` action.

- `POST /api/v1/system-enrollment-tokens`: create a new system enrollment token. Returns
  `201 Created` with `SystemEnrollmentTokenCreatedResponse` (includes the plaintext `token` field —
  store it immediately, it cannot be retrieved later).
- `GET /api/v1/system-enrollment-tokens`: list tokens with pagination. Returns
  `PaginatedResponse<SystemEnrollmentTokenResponse>` (no `token` field).
- `GET /api/v1/system-enrollment-tokens/{id}`: get a single token's metadata by UUID.
  Returns `SystemEnrollmentTokenResponse`.
- `DELETE /api/v1/system-enrollment-tokens/{id}`: soft-revoke a token (sets `revoked_at`).
  Returns `204 No Content`.

**Create request body** (`CreateSystemEnrollmentTokenRequest`):

```json
{
  "name": "MQTT Bridge Token",
  "max_uses": 5,
  "expires_in_seconds": 86400
}
```

`max_uses` and `expires_in_seconds` are optional. Omit for an unlimited, non-expiring token.

**Create response** (`201`): `SystemEnrollmentTokenCreatedResponse`

```json
{
  "id": "...",
  "token": "upt_xxxxxxxxxxxxxxxx",
  "name": "MQTT Bridge Token",
  "max_uses": 5,
  "current_uses": 0,
  "expires_at": "2026-03-05T00:00:00Z",
  "created_at": "2026-03-04T12:00:00Z",
  "created_by_user_id": "..."
}
```

**List/show response**: same fields, without `token`, with `revoked_at` added.

#### Enrollment behaviour

| Scenario                                                                                   | Result                                                                         |
| ------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------ |
| No token provided                                                                          | `Pending` — requires manual approval                                           |
| Token matches an active (non-expired, non-revoked, uses remaining) system enrollment token | `Approved` — `current_uses` incremented, `system_enrollment_token_id` recorded |
| Token provided but no match                                                                | `403 Forbidden`                                                                |

#### Key files

| File                                                                | Purpose                   |
| ------------------------------------------------------------------- | ------------------------- |
| `crates/ui/web-api/src/routes/system_enrollment_tokens.rs`          | Route handlers            |
| `crates/ui/web-api-queries/src/queries/system_enrollment_tokens.rs` | DB query helpers          |
| `crates/shared/web-api-types/src/system_enrollment_tokens.rs`       | Request/response types    |
| `crates/shared/db/src/entity/system_enrollment_token.rs`            | SeaORM entity             |
| `crates/shared/openapi-client/src/system_enrollment_tokens.rs`      | Typed HTTP client methods |

### Audit Log Endpoints

Read-only access to the audit trail. Both endpoints use the same filter parameters
(`actor_type`, `method`, `status`, `from`, `to`, `actor_id`, `page`, `per_page`).
See [Audit Logs API Reference](audit-logs.md) for the full specification.

- `GET /api/v1/audit-logs`: list tenant-scoped audit log entries
  (requires the `audit:read` action). Returns `PaginatedResponse<AuditLogResponse>`.
- `GET /api/v1/system-audit-logs`: list system-level audit log entries
  (requires the `system.audit:read` action). Returns `PaginatedResponse<SystemAuditLogResponse>`.

### `SystemServiceResponse` fields

| Field                   | Type        | Description                                                                                 |
| ----------------------- | ----------- | ------------------------------------------------------------------------------------------- |
| `id`                    | UUID        | System service identifier                                                                   |
| `capabilities`          | `string[]`  | Snake-case capability strings (e.g. `["update_tracking","graceful_shutdown"]`)              |
| `hostname`              | string      | Hostname reported at enrollment                                                             |
| `friendly_name`         | string      | Human-readable display name                                                                 |
| `ip_address`            | `string?`   | Client IP address                                                                           |
| `status`                | string      | `pending`, `approved`, `rejected`, or `deactivated`                                         |
| `client_version`        | `string?`   | Client software version                                                                     |
| `last_seen_at`          | `datetime?` | Last connect or heartbeat time                                                              |
| `created_at`            | datetime    | Row creation time                                                                           |
| `updated_at`            | datetime    | Last modification time                                                                      |
| `ping_interval_seconds` | `u32?`      | Per-service ping interval override (omitted when using the default)                         |
| `cert_lifetime_hours`   | `u32?`      | Per-service certificate lifetime override in hours (omitted when using the default)         |
| `is_embedded`           | `bool`      | `true` when the service runs inside the controller process                                  |
| `yielded_to`            | `Uuid[]?`   | External service IDs that caused this embedded service to yield. `null` when not applicable |

### Key files

| File                                                        | Purpose                                         |
| ----------------------------------------------------------- | ----------------------------------------------- |
| `crates/ui/web-api/src/routes/system_services.rs`           | Route handlers                                  |
| `crates/ui/web-api-queries/src/queries/system_services.rs`  | DB query helpers                                |
| `crates/shared/web-api-types/src/system_services.rs`        | Request/response types                          |
| `crates/shared/db/src/entity/system_service.rs`             | SeaORM entity for `system_services`             |
| `crates/shared/db/src/entity/system_service_certificate.rs` | SeaORM entity for `system_service_certificates` |
| `crates/shared/openapi-client/src/system_services.rs`       | Typed HTTP client methods                       |

## Service Operations

- `/api/v1/software-items/{id}/hosts/{host_id}/check-versions`: trigger a version check for one host
  (requires the `checks:trigger` action).
- `/api/v1/software-items/{id}/hosts/{host_id}/update`: trigger an update for one host (requires the
  `updates:trigger` action).

Update history records each attempt and stores the full command output for auditing.

**`UpdateHistoryResponse` fields** (returned by `GET /api/v1/update-history` and
`GET /api/v1/update-history/{id}`):

| Field                | Type                 | Description                                                                                                                                                                     |
| :------------------- | :------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `id`                 | UUID                 | Update history record ID                                                                                                                                                        |
| `host_id`            | UUID                 | Target host                                                                                                                                                                     |
| `host_name`          | String               | Display name of the target host                                                                                                                                                 |
| `software_item_id`   | UUID                 | Software item that was updated                                                                                                                                                  |
| `software_item_name` | String               | Name of the software item                                                                                                                                                       |
| `from_version`       | String?              | Version before the update (`null` if unknown)                                                                                                                                   |
| `to_version`         | String               | Requested target version                                                                                                                                                        |
| `status`             | UpdateStatus         | Current status — see table below                                                                                                                                                |
| `output`             | String               | Captured output (up to 50 MB; see `output_truncated`)                                                                                                                           |
| `actor_type`         | String               | Who initiated the update (`user`, `scheduler`, `mqtt`)                                                                                                                          |
| `actor_id`           | String               | UUID of the initiating user (empty for non-user actors)                                                                                                                         |
| `started_at`         | DateTime (RFC 3339)  | When the update started                                                                                                                                                         |
| `completed_at`       | DateTime (RFC 3339)? | When the update finished (`null` if still running)                                                                                                                              |
| `created_at`         | DateTime (RFC 3339)  | When the history record was created                                                                                                                                             |
| `update_category`    | String               | Classification: `security`, `bugfix`, `feature`, `unknown`                                                                                                                      |
| `interactive`        | bool                 | Whether a PTY was allocated (shows "Input Required" badge in UI)                                                                                                                |
| `output_truncated`   | bool                 | `true` if some output was dropped because it exceeded the 50 MB cap. A system notice line appears at the truncation point in `output` and the UI shows an amber warning banner. |

**`UpdateStatus` values** in history responses:

| Value              | Meaning                                                                                                                                                 |
| :----------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `queued`           | Batch item waiting for a preceding item on the same host to complete. Counts as `update_in_progress` in MQTT state.                                     |
| `pending`          | Dispatched to the agent; not yet started. Holds the per-host active lock.                                                                               |
| `in_progress`      | Agent is executing the update. Holds the per-host active lock.                                                                                          |
| `awaiting_restart` | Update applied but a system restart is required before it takes effect (not terminal). Holds the per-host active lock.                                  |
| `completed`        | Update succeeded (terminal).                                                                                                                            |
| `failed`           | Update failed (terminal): the agent reported a real failure outcome.                                                                                    |
| `interrupted`      | Outcome unknown (terminal): the executing connection was lost or the update exceeded its time budget before reporting a result. Distinct from `failed`. |

Triggers return **HTTP 409** if another update in a host-blocking status (`pending`, `in_progress`, or
`awaiting_restart`) already exists for the target host, across all update types.

## Software Item Version Check Endpoints

These endpoints trigger granular per-item version checks. Both require the `checks:trigger` action.

### `POST /api/v1/software-items/{id}/check-versions`

Trigger a version check for a specific software item across all assigned hosts. The controller resolves the
`execution_site` for each host's plugin assignments and routes work accordingly:

- **Controller-side** (`execution_site = "controller"`, or `"auto"` with `ControllerSideFetchReleases` capability
  — e.g. GitHub Releases, Docker Registry): `fetch_releases` runs directly on the controller. The
  `host_software_items` table is updated immediately and MQTT states are pushed to connected clients.
- **Agent-side** (`execution_site = "agent"`, or `"auto"` without the controller capability): a `CheckVersions`
  wire message is sent to the host's agent.

**Path parameters**: `id` — software item UUID.

**Response** (`200`): `TriggerVersionCheckResponse`

```json
{
  "agents_notified": 2,
  "controller_checks_run": 1,
  "message": "Version check triggered for 2 agent(s), 1 controller-side check(s) run"
}
```

**Error responses**:

- `404` — software item not found or not active.
- `404` — no hosts assigned to the software item, or no applicable plugin assignments found.

### `POST /api/v1/software-items/{id}/hosts/{host_id}/check-versions`

Trigger a version check for a specific software item on a specific host. Resolves `execution_site` for all
plugin assignments on the host and routes work the same way as the bulk endpoint above.

**Path parameters**: `id` — software item UUID, `host_id` — host UUID.

**Response** (`200`): `TriggerVersionCheckResponse`

```json
{
  "agents_notified": 0,
  "controller_checks_run": 1,
  "message": "Controller-side check completed"
}
```

**Error responses**:

- `404` — software item not found or not active.
- `404` — host not found.
- `404` — host is not assigned to this software item.
- `404` — no agent found for host and no controller-side plugins are configured.

### Response types

Types are defined in `crates/shared/web-api-types/src/software_items.rs`:

| Type                          | Fields                                                                                                                                                                                                                                                                                                                                                    |
| ----------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `TriggerVersionCheckResponse` | `agents_notified` (u32), `controller_checks_run` (u32, default `0`), `message` (String)                                                                                                                                                                                                                                                                   |
| `SoftwareItemResponse`        | `id`, `name`, `plugins` (Vec&lt;String&gt; -- distinct plugin types), `enabled`, `featured`, `last_checked_at`, `host_count`, `installed_version` (Option -- present only when `host_id` filter is used), `latest_version` (Option), `update_available`, `created_at`, `updated_at`, `icon_url` (Option&lt;String&gt; -- HTTPS URL to an icon/logo image) |
| `SoftwareItemDetailResponse`  | Extends `SoftwareItemResponse` with `hosts: Vec<SoftwareItemHostSummary>`                                                                                                                                                                                                                                                                                 |
| `SoftwareItemHostSummary`     | `host_id`, `hostname`, `friendly_name`, `plugins` (Vec&lt;HostPluginRoleSummary&gt;), `installed_version`, `installed_version_detected_at`, `latest_version` (Option), `latest_release_metadata` (Option), `update_available`, `last_updated_at`, `linked_at`                                                                                             |
| `HostPluginRoleSummary`       | `role` (PluginRole), `plugin_config_id` (Option), `plugin_config_name` (Option), `plugin_type`, `package_identifier`, `config` (Option), `execution_site`                                                                                                                                                                                                 |
| `HostSoftwareAssignment`      | `host_id`, `plugins` (Vec&lt;HostPluginRoleAssignment&gt;)                                                                                                                                                                                                                                                                                                |
| `HostPluginRoleAssignment`    | `role` (PluginRole), `plugin_type`, `plugin_config_id` (Option), `plugin_config` (Option -- inline create), `package_identifier`, `config` (Option), `execution_site` (default `"auto"`)                                                                                                                                                                  |
| `UpdateHostAssignmentRequest` | `role` (PluginRole), `plugin_type` (Option), `plugin_config_id` (Option), `plugin_config` (Option), `package_identifier` (Option), `config` (Option), `execution_site` (Option)                                                                                                                                                                           |
| `TriggerUpdateRequest`        | `to_version` (String), `release_info` (Option -- `{ tag, release_url, assets }`)                                                                                                                                                                                                                                                                          |
| `TriggerUpdateResponse`       | `update_history_id` (Uuid), `status` (TriggerUpdateStatus -- `pending`, `queued`)                                                                                                                                                                                                                                                                         |

**`latest_version` and `update_available`** are populated by the controller at read time:

- `latest_version` is stored per-host on `host_software_items.latest_version`. It is populated by:
  - Agent-side `fetch_releases` plugins (Homebrew, APT) via the `VersionCheckResults` WebSocket handler.
  - The controller scheduler's Phase A for controller-side plugins (GitHub Releases, Docker Registry).
  - The manual `check-versions` endpoints when a plugin's `execution_site` routes to the controller
    (either explicitly `"controller"`, or `"auto"` with `ControllerSideFetchReleases` capability).

  `null` when no upstream version has been resolved yet.

- At the item level (`SoftwareItemResponse`), `latest_version` is derived as the maximum across all
  hosts' per-host `latest_version` values.
- `update_available` at the item level is `true` if any assigned host has an `installed_version`
  that differs from its per-host `latest_version` (and both are known; string equality). At the
  host level (`SoftwareItemHostSummary`), it is `true` when both `installed_version` and
  `latest_version` are non-null and differ.
- `last_checked_at` on `SoftwareItemResponse` is updated in a single batch `UPDATE` after the
  `VersionCheckResults` WebSocket message is processed, covering all items that had at least one
  successful result.

See [Software Item Entity](../architecture/software-item-entity.md) for the full field reference.

### Key files

| File                                                          | Purpose                                                                    |
| ------------------------------------------------------------- | -------------------------------------------------------------------------- |
| `crates/ui/web-api/src/routes/software_items.rs`              | Route handlers (`check_versions`, `check_versions_host`, `trigger_update`) |
| `crates/ui/web-api/src/routes/service_ws/handler/messages.rs` | `VersionCheckResults` handler (updates `last_checked_at`)                  |
| `crates/shared/web-api-types/src/software_items.rs`           | Response and request types                                                 |

## Scheduler Endpoints

All scheduler endpoints require the `scheduler:manage` action.

### `GET /api/v1/scheduler/tasks`

List all scheduled tasks for the tenant.

**Response** (`200`): `Vec<ScheduledTaskResponse>`

```json
[
  {
    "id": "019...",
    "task_type": "auth_cleanup",
    "label": "Auth Cleanup",
    "interval_seconds": 300,
    "jitter_seconds": 30,
    "enabled": true,
    "task_config": null,
    "last_run_at": "2026-02-15T12:00:00Z",
    "next_run_at": "2026-02-15T12:05:00Z",
    "is_running": false,
    "last_error": null,
    "run_count": 42,
    "created_at": "2026-02-15T00:00:00Z",
    "updated_at": "2026-02-15T12:00:00Z"
  }
]
```

### `GET /api/v1/scheduler/tasks/{id}`

Get a single scheduled task by UUID.

**Response** (`200`): `ScheduledTaskResponse`

### `PUT /api/v1/scheduler/tasks/{id}`

Update a scheduled task. All fields are optional.

**Request body** (`UpdateScheduledTaskRequest`):

```json
{
  "interval_seconds": 43200,
  "jitter_seconds": 300,
  "enabled": true,
  "task_config": { "custom_key": "value" }
}
```

- `interval_seconds`: how often the task runs (in seconds). Must be > 0. Updating the interval recomputes `next_run_at`.
- `jitter_seconds`: random jitter added to the interval to spread load (in seconds). Must be >= 0.
- `enabled`: toggle task on/off.
- `task_config`: JSON value. Send `null` to clear.

**Response** (`200`): `ScheduledTaskResponse`

### `POST /api/v1/scheduler/tasks/{id}/trigger`

Trigger immediate execution. Sets `next_run_at = now` so the task becomes eligible on the next scheduler poll cycle.

**Response** (`200`): `TriggerScheduledTaskResponse`

```json
{
  "triggered": true,
  "message": "Task will execute on next scheduler poll"
}
```

### Response types

Types are defined in `crates/shared/web-api-types/src/scheduler.rs`:

| Type                           | Fields                                                                                                                                                                                        |
| ------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ScheduledTaskResponse`        | `id`, `task_type`, `label`, `interval_seconds`, `jitter_seconds`, `enabled`, `task_config`, `last_run_at`, `next_run_at`, `is_running`, `last_error`, `run_count`, `created_at`, `updated_at` |
| `UpdateScheduledTaskRequest`   | `interval_seconds?`, `jitter_seconds?`, `enabled?`, `task_config?`                                                                                                                            |
| `TriggerScheduledTaskResponse` | `triggered`, `message`                                                                                                                                                                        |

### Key files

| File                                            | Purpose                |
| ----------------------------------------------- | ---------------------- |
| `crates/ui/web-api/src/routes/scheduler.rs`     | Route handlers         |
| `crates/shared/web-api-types/src/scheduler.rs`  | Request/response types |
| `crates/shared/db/src/entity/scheduled_task.rs` | SeaORM entity          |

## Notification Endpoints

Full CRUD for notification channels, rules, and a delivery log. See [Notifications API](notifications.md) for
the complete endpoint reference with request/response examples.

- `POST /api/v1/notifications/channels`: create a channel (requires the `notifications:manage` action).
- `GET /api/v1/notifications/channels`: list channels, paginated (requires the `notifications:read` action).
- `GET /api/v1/notifications/channels/{id}`: get a channel (requires the `notifications:read` action).
- `PUT /api/v1/notifications/channels/{id}`: update a channel (requires the `notifications:manage` action).
- `DELETE /api/v1/notifications/channels/{id}`: delete a channel (requires the `notifications:manage` action).
- `POST /api/v1/notifications/channels/{id}/test`: send a test notification (requires the `notifications:manage` action).
- `POST /api/v1/notifications/rules`: create a rule (requires the `notifications:manage` action).
- `GET /api/v1/notifications/rules`: list rules, paginated and filterable (requires the `notifications:read` action).
- `GET /api/v1/notifications/rules/{id}`: get a rule (requires the `notifications:read` action).
- `PUT /api/v1/notifications/rules/{id}`: update a rule (requires the `notifications:manage` action).
- `DELETE /api/v1/notifications/rules/{id}`: delete a rule (requires the `notifications:manage` action).
- `GET /api/v1/notifications/log`: list delivery log, paginated (requires the `notifications:read` action).
- `POST /api/v1/notifications/callback/{channel_type}/{channel_id}`: generic notification
  callback (public, plugin-specific verification).

Channel types are plain strings validated against registered plugins via
`notification_supported_types()`: `webhook` (always available), `telegram` and `email`
(feature-gated).

## API Error Responses - Detailed

All web API error responses use a consistent JSON format defined by `ErrorResponse`
(`crates/shared/web-api-types/src/error.rs`):

```json
{
  "error": "Human-readable error message",
  "code": "optional_machine_readable_code"
}
```

The `code` field is optional and serializes as `null` when not set. It is used where a machine-readable code adds
value (e.g. `"not_found"` for the 404 fallback, `"agent_version_too_old"` for version checks).

### Helper functions

`crates/ui/web-api/src/error_response.rs` provides two helpers:

- `error_response(status, message) -> Response` — most common case, no code field
- `error_response_with_code(status, message, code) -> Response` — includes a machine-readable code

All route handlers, middleware rejections, and custom `IntoResponse` impls use these helpers instead of constructing raw
tuples.

### Convention

- **Do**: `error_response(StatusCode::BAD_REQUEST, "Invalid input")`
- **Do not**: `(StatusCode::BAD_REQUEST, "Invalid input").into_response()`
- **Do not**: construct `Json(serde_json::json!({"error": "..."}))` manually
- The 404 fallback uses `error_response_with_code` for the JSON path; the HTML path returns a plain-text "Not Found".
- WebSocket endpoints (`service_ws/`) are excluded — they use protocol-level error handling, not JSON responses.

### Frontend integration

The frontend (`frontend/src/lib/api.ts`) uses `extractErrorMessage(res)` to parse error responses. It tries to parse
JSON and extract the `error` field; falls back to the raw response text if parsing fails. The `ErrorResponse` TypeScript
interface is defined in `frontend/src/lib/types.ts`.

## API Rate Limiting - Detailed

Database-backed per-IP rate limiting protects public authentication endpoints from brute-force attacks, credential
stuffing, and abuse. All rate limit state is in the `api_rate_limits` table, making it HA-safe across multiple
controller instances.

### Rate-limited endpoints

| Endpoint                                  | Limit         | Key format                                |
| ----------------------------------------- | ------------- | ----------------------------------------- |
| `POST /api/v1/auth/login`                 | 10 req/min/IP | `/api/v1/auth/login:{ip}`                 |
| `POST /api/v1/auth/register`              | 10 req/min/IP | `/api/v1/auth/register:{ip}`              |
| `POST /api/v1/auth/refresh`               | 10 req/min/IP | `/api/v1/auth/refresh:{ip}`               |
| `POST /api/v1/oauth/device_authorization` | 10 req/min/IP | `/api/v1/oauth/device_authorization:{ip}` |
| `POST /api/v1/oauth/token`                | 12 req/min/IP | `/api/v1/oauth/token:{ip}`                |

Endpoints **not** rate-limited: logout (requires valid refresh token), device/approve (requires auth), OIDC (external
IdP interaction), all authenticated endpoints (require valid JWT/API token).

### WebSocket rate limiting

The `/api/v1/ws/service` WebSocket endpoint has its own per-IP rate limiting, applied **before** the WebSocket upgrade:

| Key format          | Limit       | Trigger                    | Fail mode                     |
| ------------------- | ----------- | -------------------------- | ----------------------------- |
| `ws_connect:{ip}`   | 30 req/60s  | Every connection attempt   | Fail-closed (503 on DB error) |
| `ws_auth_fail:{ip}` | 10 req/300s | After failed bearer lookup | Fail-closed (503 on DB error) |

Unlike the HTTP rate limiter middleware (which fails open), the WebSocket rate limiter **fails closed** on DB errors.
This prevents bypass under database pressure. The check is in `service_ws()` in
`crates/ui/web-api/src/routes/service_ws/mod.rs`.

### Implementation

- **Store**: `crates/ui/web-api-auth/src/auth/rate_limit.rs` — `RateLimitStore` with sliding-window counter algorithm using
  atomic upserts.
- **Middleware**: `crates/ui/web-api/src/middleware/rate_limit.rs` — `rate_limit_auth` middleware with
  `LazyLock<HashMap>` endpoint config. Fails open on store errors.
- **Entity**: `crates/shared/db/src/entity/api_rate_limit.rs` — SeaORM entity for the `api_rate_limits` table (columns:
  `key` TEXT PK, `request_count` INTEGER, `window_start` TIMESTAMP, `expires_at` TIMESTAMP).
- **Migration**: `crates/shared/db/src/migration/m20260209_000001_initial.rs`.
- **Cleanup**: expired entries are pruned every 5 minutes by the controller's periodic cleanup task.

### Response format

When rate-limited, the API returns HTTP 429 with a JSON `ErrorResponse` body and a `Retry-After` header:

```json
{ "error": "Too many requests, please try again later" }
```

### Adding a new rate-limited endpoint

1. Add an entry to the `RATE_LIMITS` HashMap in `crates/ui/web-api/src/middleware/rate_limit.rs`.
1. Update the table in this section.

## Pagination - Detailed

All list endpoints that can grow unboundedly use server-side pagination with a consistent response envelope. Shared
types are defined in `crates/shared/web-api-types/src/pagination.rs`.

### Query parameters

| Parameter  | Type | Default | Description                        |
| ---------- | ---- | ------- | ---------------------------------- |
| `page`     | u64  | 1       | Page number (1-indexed)            |
| `per_page` | u64  | 20      | Items per page (clamped to 1–1000) |

### Response envelope

All paginated endpoints return a `PaginatedResponse<T>`:

```json
{
  "items": [...],
  "total": 42,
  "page": 1,
  "per_page": 20,
  "total_pages": 3
}
```

### Paginated endpoints

| Endpoint                             | Query struct                                             | Notes                                                                 |
| ------------------------------------ | -------------------------------------------------------- | --------------------------------------------------------------------- |
| `GET /api/v1/services`               | `ListServicesQuery` (includes `page`/`per_page`)         | Filterable by `capability`, `status`                                  |
| `GET /api/v1/system-services`        | `ListSystemServicesQuery` (includes `page`/`per_page`)   | Filterable by `capability`, `status`                                  |
| `GET /api/v1/hosts`                  | `PaginationParams`                                       |                                                                       |
| `GET /api/v1/software-items`         | `ListSoftwareItemsParams`                                | Filterable by `featured` (bool), `host_id` (UUID), `updatable` (bool) |
| `GET /api/v1/update-history`         | `UpdateHistoryQuery` (includes `page`/`per_page`)        | Filterable by `host_id`, `software_item_id`, `status`                 |
| `GET /api/v1/plugin-configs`         | `PaginationParams`                                       |                                                                       |
| `GET /api/v1/enrollment-tokens`      | `ListEnrollmentTokensQuery` (includes `page`/`per_page`) |                                                                       |
| `GET /api/v1/notifications/channels` | `PaginationParams`                                       |                                                                       |
| `GET /api/v1/notifications/rules`    | `ListRulesQuery` (includes `page`/`per_page`)            | Filterable by `channel_id`, `event_type`                              |
| `GET /api/v1/notifications/log`      | `PaginationParams`                                       |                                                                       |
| `GET /api/v1/update-batches`         | `UpdateBatchListQuery` (includes `page`/`per_page`)      | Filterable by `status`                                                |
| `GET /api/v1/software-ignores`       | `PaginationParams`                                       |                                                                       |

### Endpoints NOT paginated (already bounded)

| Endpoint                      | Reason                                            |
| ----------------------------- | ------------------------------------------------- |
| `GET /api/v1/settings/mqtt`   | Bounded by `MqttMaxClientsPerTenant` (default 10) |
| `GET /api/v1/auth/api-tokens` | Per-user, typically small                         |

### Adding pagination to a new endpoint

For endpoints with an existing query struct, add `page: Option<u64>` and `per_page: Option<u64>` fields directly
(serde_urlencoded does not support `#[serde(flatten)]`) and provide a `pagination()` helper method. For endpoints
without an existing query struct, use `Query<PaginationParams>` as a new extractor.

### Key files

| File                                            | Purpose                                                                                                       |
| ----------------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `crates/shared/web-api-types/src/pagination.rs` | `PaginationParams`, `ResolvedPagination`, `PaginatedResponse<T>`                                              |
| `crates/shared/web-api-types/src/prelude.rs`    | Convenience re-exports of ~35 commonly used request/response types (`use uptrakit_web_api_types::prelude::*`) |

## SSE Endpoints

Two SSE (Server-Sent Events) endpoints provide real-time push notifications:

- `GET /api/v1/events/stream` — Authenticated (requires the `services:read` action). Pushes admin events for the
  user's tenant (host/service/software changes, version checks, updates, discovery).

See [SSE Events API](sse-events.md) for full event format documentation.
