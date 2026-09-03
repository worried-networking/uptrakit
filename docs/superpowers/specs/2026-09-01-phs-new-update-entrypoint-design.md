---
schema: sdd.review.spec-doc.v1
producer:
  step_ref: sdd-spec.write-spec
  iteration: 1
run:
  root_bead_id: uptrakit-b2rl1
spec: uptrakit-spec-2026-09-01-phs-new-update-entrypoint
status: approved
---

# PHS discovery: support the new community-scripts update entrypoint

## Problem and goal

The Proxmox-helper-scripts (PHS) discovery plugin fails on hosts that carry the
new community-scripts update entrypoint. Throughout this spec, "update
entrypoint" and `/usr/bin/update` name the community-scripts-generated shell
script on the managed host (the upstream artifact's literal name) — not
Uptrakit's Update concept (an instruction sent to an Agent). Two independent
defects cause this:

1. **Unreadable file.** The new generator installs `/usr/bin/update` with mode
   `0711 root:root`. `discover_software`
   (`crates/plugins/discovery/proxmox-helper-scripts/src/plugin.rs`) reads the
   file unprivileged. The read exits 1 (`Permission denied`), which is neither
   success nor the absent-sentinel 44, so the plugin bails and autodiscovery
   skips the whole plugin for that host — silently, every cycle.
2. **No literal CT URL.** The new entrypoint composes the CT-script URL from
   shell variables (`COMMUNITY_SCRIPTS_URL`, `UPDATE_SCRIPT_NAME`).
   `parse_phs_scripts` (`discovery.rs`) scans only for literal URL prefixes
   built from `SOURCES`, so it returns nothing even when the file is readable.

Live impact: `paperless` and `n8n` fail every discovery cycle; every container
update flips one more host to the new format, so the failure count grows.

Goal: PHS discovery works on both entrypoint formats; a present-but-unreadable
update script produces an operator-visible signal instead of a silent
per-cycle log line.

## Chosen approach

### Privileged read fallback (Defect 1, decision D1 = option B)

- Add a fixed-argument sudo grant to
  `ProxmoxHelperScriptsPlugin::required_sudo_commands`:
  `SudoCommandEntry::new("cat", …).with_args_suffix("/usr/bin/update")`.
  The generated sudoers line permits exactly `cat /usr/bin/update` — no
  wildcard, no helper script. The human chose this over a helper script for
  transparency: the grant is readable as-is in the sudoers drop-in.
- Read flow in `discover_software`:
  1. Keep the existing unprivileged sentinel read (absent → exit 44 → empty
     result; success → content). Old `0755` hosts never pay a sudo round-trip.
  2. On present-but-unreadable (non-zero, non-44), retry with
     `CommandSpec::exec("cat", [UPDATE_SCRIPT_PATH]).privileged()`. This
     matches the sudoers entry token-for-token.
  3. If the privileged retry also fails (for example a sudoers drop-in that
     predates the new grant), bail with `PluginError::PluginInternal` as
     today. Visibility now comes from the notification path below.
- Both the local agent and agent-ssh share `SudoAwareCommandExecutor`; one
  plugin change covers both (fact F8). Hosts need one sudoers re-sync
  (bootstrap / update-sudoers) to receive the grant — no path re-renders
  sudoers on agent self-update, and both re-sync paths are
  operator-triggered (`sync.rs` / root-only `bootstrap-host`). Rollout
  ordering: run the sudoers re-sync together with (or before) the agent
  rollout; a host missed by the re-sync surfaces exactly once via the
  deduplicated notification below — that per-host event is the designed
  signal for the manual re-sync remedy, not incidental spam.

### New-format parsing (Defect 2, decision D3)

- Extend `parse_phs_scripts` with a second, line-based extraction pass used
  when the literal-prefix scan finds nothing:
  - Extract the literal `export KEY="VALUE"` lines for `UPDATE_SCRIPT_NAME`
    and `COMMUNITY_SCRIPTS_URL`. Plain string parsing only — trim, match the
    `export KEY=` prefix, strip one layer of quotes. Never evaluate shell.
    Values that contain shell metacharacters or substitution syntax are
    rejected as non-literal.
  - Match the extracted `COMMUNITY_SCRIPTS_URL` base against `SOURCES` by
    EXACT string equality with each source's two canonical base forms,
    DERIVED from the existing prefix builders — `ct_prefix()` and
    `ct_prefix_alt()` minus the trailing `ct/` segment (trailing slash
    normalized) — never re-composed by hand from `<owner>/<repo>/<branch>`
    alone: `PhsSource.scripts_root` inserts a path segment before `ct/`
    (`path_root()`), and the upstream migrator derives the base by stripping
    only the `/ct/*` tail (`base="${legacy%/ct/*}"`, core.func:302), so a
    source with a non-empty `scripts_root` (the `worried-networking/uptrakit`
    PVEHS source, `scripts_root: "scripts/pvehs"`) migrates to a base like
    `https://raw.githubusercontent.com/worried-networking/uptrakit/main/scripts/pvehs`
    that a hand-composed owner/repo/branch form would silently fail to
    match —
    never a prefix/`starts_with` test on a composed URL: a base carrying
    embedded traversal segments (for example
    `…/raw/main/ct/x/../../../attacker/repo/raw/main`) satisfies a prefix
    check while URL path normalization redirects the fetch outside the
    allowlist. On match, the file-derived string is discarded and the
    emitted `script_url` is `source.ct_url(slug)` built purely from the
    matched static source plus the validated slug — the same canonical-URL
    invariant the literal scanner already keeps (it emits
    `source.ct_url(slug)`, never text from the file). An unknown base
    resolves to no match — the allowlist stays a security control, same
    terminal behavior as today's unmatched file (empty result, debug log).
  - The slug is `UPDATE_SCRIPT_NAME`, validated by the existing
    `is_valid_slug`. `SCRIPT_SLUG` is not used as the identifier: the old
    format derived the identifier from the URL path, and `UPDATE_SCRIPT_NAME`
    is the URL-path component in the new format.
- The literal-prefix scanner stays untouched; both formats coexist across the
  fleet during migration (fact F1: `migrate_update_entrypoint` converges
  hosts one update at a time).
- `community-scripts/core` is NOT added to `SOURCES` (decision D4): it hosts
  only the shared update helper, no CT scripts; `COMMUNITY_SCRIPTS_URL` on
  generated entrypoints points at ProxmoxVE/ProxmoxVED, which are already
  allowlisted.

### Operator-visible discovery errors (decision D2 = option A)

- Add `NotificationEventDetails::DiscoveryFailed { error: String }` and
  `NotificationEventType::DiscoveryFailed => "discovery_failed"`
  (`wire_safe_enum!` gives older clients the `Other(String)` fallback).
- Emit controller-side in the service-WS discovery-results handler
  (`crates/ui/web-api/src/routes/service_ws/handler/messages/discovery.rs`),
  mirroring the existing `NewSoftwareDiscovered` emit. Ordering constraint:
  `payload` is moved by value into
  `crate::queries::autodiscovery::process_discovery_results(...)`, so the
  scan of `payload.results` (error entries with `plugin_type` + `error`
  set, AND per-plugin-type success for the dedup-clear path below) must be
  precomputed BEFORE that call — the same scan-before-move pattern the
  existing `this_page_count` computation uses in
  `process_discovery_page_for_host`. Reports are paginated and the handler
  runs once per page, so the emit mirrors the `NewSoftwareDiscovered`
  pattern in FULL: per-page error/success scans accumulate in the
  `ReportTracker` (keyed by `report_id`, like `add_discovered_count`), and
  both the emit and the dedup-clear below execute only on the final page
  (`PageOutcome::Final`) — one idempotent evaluation per report, so a
  dropped or failed intermediate page never emits a half-report signal or
  clears an entry a later page would contradict. Emit one event per
  `(host, plugin_type)`. A single report can carry MULTIPLE results for one
  `plugin_type`: the controller sends one `DiscoveryPluginAssignment` per
  enabled plugin config of a type (the `for cfg in configs` loop in
  `crates/ui/web-api/src/routes/service_ws/handler/discovery.rs`), and
  `paginate.rs::normalize` splits an oversized result into chunks that each
  clone `error`. The final-page evaluation therefore aggregates per key
  with ERROR PRECEDENCE: if ANY entry for `(host, plugin_type)` in the
  accumulated report carries `error`, the key counts as failing (episode
  continues or starts — insert and emit only when the key is absent, per
  the dedup rule below); the success-clear runs ONLY when the report
  contains no error entry for that key. A broken config beside a healthy
  sibling config thus keeps its episode open (no masking) without the
  clear-then-re-emit per-cycle flap the gate decision excludes. The
  existing warn in `process_discovery_results` stays.
- Deduplicate in controller memory, keyed `(host_id, plugin_type)` with the
  last error string: emit only when the key is ABSENT (first failure of an
  episode); a later cycle whose error message differs updates the stored
  string WITHOUT re-emitting — plugin error strings embed variable
  components (exit codes, fetched URLs), so a message-change re-emit would
  flap between alternating transient variants and reintroduce per-cycle
  spam, which the gate decision excludes. Clear the entry when the same
  plugin type later reports success; that ends the episode, so a recurrence
  after a healthy cycle emits again. Entries for since-deleted hosts stay
  in the map until controller restart — bounded by `(host, plugin type)`
  pairs and in-memory only, acceptable at single-deployment scale; no
  eviction hook is required. The dedup guard
  is NEW logic at the emit site — the `NotificationDispatcher` pipeline has
  no suppression capability, and no existing event type dedups; the
  notifications subsystem is reused for delivery only. The map lives as a
  new field on `NotificationState`
  (`crates/ui/controller-core/src/notification.rs`, reachable in the handler
  via `AppState.notification`), shaped
  `Arc<parking_lot::RwLock<HashMap<(Uuid, PluginTypeId), String>>>` after the
  `EventBroadcaster.channels` precedent in the same file — the key stays the
  typed `PluginTypeId` the emit site already holds
  (`DiscoveryPluginResult.plugin_type`; the type derives `Eq`/`Hash` for
  identifier-key use), never a downgraded bare `String`; the guard is
  dropped before any `.await`, and no `static`/`OnceLock` is used.
  A controller restart re-emits at most once per persistent condition —
  acceptable for a single-deployment setup. No persistence, no UI surface
  (option B rejected).

## Decision log

| #   | Question                                                                | Answer                                                                                                                                                  | Rationale                                                                                                                                                                                                                              |
| --- | ----------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| D1  | Privileged-read mechanism for `/usr/bin/update` (gate `uptrakit-zg190`) | B: sudoers grant for `cat /usr/bin/update` (fixed argument)                                                                                             | Human decision: transparency — the grant is readable directly in the sudoers file. Overrode recommendation A (helper script). Mechanism exists: `SudoCommandEntry.args_suffix` renders a fixed-argument entry (`traits.rs`).           |
| D2  | Operator signal for PHS discovery errors (gate `uptrakit-ef9y9`)        | A: deduplicated `NotificationEvent`                                                                                                                     | Human accepted recommendation. Smallest change that meets the requirement; reuses the notifications subsystem for delivery (the dedup guard itself is new emit-site logic — the dispatcher has no suppression); keeps the warning log. |
| D3  | New-format parse semantics                                              | Literal `export` line extraction, no shell eval; base resolved against `SOURCES`; slug = `UPDATE_SCRIPT_NAME` via `is_valid_slug`; `SCRIPT_SLUG` unused | Settled from code + probe facts; no eval of untrusted file content (architecture rule: custom scripts are untrusted input); preserves old URL-derived identifier semantics.                                                            |
| D4  | Add `community-scripts/core` to `SOURCES`?                              | No                                                                                                                                                      | It hosts the shared update helper only, no CT scripts; generated entrypoints still point `COMMUNITY_SCRIPTS_URL` at ProxmoxVE/VED. Source-bead requirement 3 answered with this rationale.                                             |

## Non-goals / out of scope

- The transient read errors on old-format `0755` hosts (a read racing a
  container update rewriting the file). Named separate and low-severity by
  the source bead. Deferred bead: `uptrakit-def-phs-transient-read-race`.
- Persisted discovery-error state and a web-UI surface (gate option B,
  rejected). Already covered by the open async-op failure-surface spec
  (`uptrakit-spec-2026-08-24-async-op-failure-surface`, Plans 2–3: a
  `host_discovery_failures` table plus REST/UI) — no duplicate deferred bead.
- Adding `community-scripts/core` to `SOURCES` (decision D4).
- Any change to the PHS update-execution path (`/usr/bin/update` execution,
  PTY handling) — this spec touches discovery only.
- Base-OS container handling where `SCRIPT_SLUG` may diverge from
  `UPDATE_SCRIPT_NAME` (covered by the existing base-OS compatibility spec
  work, not re-opened here).

## Documentation deliverables

- `docs/development/autodiscovery-internals.md` — PHS section: both entrypoint
  formats, the new-format extraction rules, the privileged-read fallback.
- `docs/security/sudoers-management.md` — grants table: add the
  `cat /usr/bin/update` fixed-argument entry; note why a fixed argument (no
  wildcard) avoids the documented `cat` wildcard hazard.
- `docs/development/notifications.md` — event variant table + emit-site table:
  `DiscoveryFailed`.
- `docs/api/notifications.md` and `docs/end-user/notifications.md` — event
  type tables: `discovery_failed`. `docs/end-user/` is symlinked into the
  website: run `zola check`.
- Regenerated API artifacts: `./scripts/regen-api.sh` →
  `crates/ui/web-api/openapi.json` + `frontend/src/lib/api/generated/`
  (the `NotificationEventType` schema gains a value).
- Frontend label maps: `NotificationLogView.svelte`,
  `NotificationRulesSettings.svelte` (new event type label).
- No wire-type change (`DiscoveryResultsPayload` unchanged) — no AsyncAPI
  regen.
- No ADR: no architecture change; every mechanism used is an existing,
  documented pattern.

## Validation (assumption ledger)

| #   | Assumption                                                                                                                                                                                                                                                                                              | Status   | Evidence                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A1  | The new entrypoint is generated by `write_update_entrypoint` with five literal `export` lines; the effective CT URL is `COMMUNITY_SCRIPTS_URL + /ct/ + UPDATE_SCRIPT_NAME + .sh`                                                                                                                        | tested   | Probes recorded in CHECKPOINT "probes 1" on `uptrakit-8ce54`: `gh api repos/community-scripts/core/contents/core/core.func` (generator at core.func:232), `gh api repos/community-scripts/core/contents/misc/update.sh`                                                                                                                                                                                                                             |
| A2  | Mode `0711` is inherent to the generator (mktemp 0600 + chmod +x), fleet-wide for new-format hosts                                                                                                                                                                                                      | tested   | Same generator probe; observed `stat -c %a` = 711 on paperless + n8n (source bead verification table)                                                                                                                                                                                                                                                                                                                                               |
| A3  | The unprivileged read fails on `0711`                                                                                                                                                                                                                                                                   | tested   | Live host: `su uptrakit -c 'cat /usr/bin/update'` → `Permission denied` (source bead); controller journald shows exit 1 per cycle                                                                                                                                                                                                                                                                                                                   |
| A4  | `SudoCommandEntry.args_suffix` renders a fixed-argument sudoers entry usable for `cat /usr/bin/update`                                                                                                                                                                                                  | tested   | Code inspection: `crates/plugins/infrastructure/core/src/traits.rs` (`args_suffix` contract: whitespace-delimited tokens appended after the resolved path) + rendering sites `crates/core/agent-ssh-runtime/src/operations/sync.rs` / `bootstrap.rs` and `crates/core/agent-runtime/src/cli.rs`; precedent: pacman's fixed `-Sy` suffix                                                                                                             |
| A5  | Exit-44 sentinel discriminates absent from unreadable; non-44 non-zero reaches the bail path                                                                                                                                                                                                            | tested   | Code inspection: `plugin.rs` `discover_software` (`UPDATE_SCRIPT_ABSENT_EXIT = 44`) + the live exit-1 failures in the controller log                                                                                                                                                                                                                                                                                                                |
| A6  | Live new-format hosts carry `COMMUNITY_SCRIPTS_URL` values that resolve against the existing `SOURCES` allowlist                                                                                                                                                                                        | tested   | Live file content (source bead): `https://github.com/community-scripts/ProxmoxVE/raw/main` — the `github.com/<o>/<r>/raw/<b>` form already built from `SOURCES`                                                                                                                                                                                                                                                                                     |
| A7  | Discovery error results reach the controller with `plugin_type` + `error` set, at the site that logs the warn                                                                                                                                                                                           | tested   | Code inspection: `crates/ui/web-api-queries/src/queries/autodiscovery/mod.rs` (`process_discovery_results` error-skip arm)                                                                                                                                                                                                                                                                                                                          |
| A8  | The sudo grant fixes discovery end-to-end on a real `0711` host                                                                                                                                                                                                                                         | deferred | Needs the built agent + re-synced sudoers (artifacts implementation builds). Probe inside the implementing task: re-sync sudoers on `paperless`, run one discovery cycle, assert the PHS item appears and the cycle logs no error. Halt on failure. Could not run earlier: no build with the grant exists yet                                                                                                                                       |
| A9  | The D2 emit site can see `payload.results`: the scan must run before `payload` moves by value into `process_discovery_results`, per the existing `this_page_count` precedent                                                                                                                            | tested   | Code inspection: `crates/ui/web-api/src/routes/service_ws/handler/messages/discovery.rs` (`this_page_count` scan precedes the by-value call; the `NewSoftwareDiscovered` emit uses only pre-computed scalars) + `process_discovery_results` signature takes `DiscoveryResultsPayload` by value (`crates/ui/web-api-queries/src/queries/autodiscovery/mod.rs`)                                                                                       |
| A10 | The D2 dedup-map key type is usable as-is: `PluginTypeId` derives `Eq`/`Hash`, and the emit site holds it as `DiscoveryPluginResult.plugin_type`                                                                                                                                                        | tested   | Code inspection: `crates/shared/types/src/plugin_type_id.rs` (derive list includes `Eq`, `Hash`) + `crates/shared/wire/src/payloads.rs` (`DiscoveryPluginResult.plugin_type: PluginTypeId`); independently confirmed by two review lenses                                                                                                                                                                                                           |
| A11 | Discovery reports are paginated with a final-page marker the emit can anchor on: `process_discovery_page_for_host` runs per page, branches on `PageOutcome::{Final,Pending}`, and accumulates per-report state in `ReportTracker` for the existing `NewSoftwareDiscovered` emit                         | tested   | Code inspection: `crates/ui/web-api/src/routes/service_ws/handler/messages/discovery.rs` (`PageOutcome::Final { accumulated_discovered_count }` emit arm; `PageOutcome::Pending` → `report_tracker.add_discovered_count(p.report_id, …)`)                                                                                                                                                                                                           |
| A12 | The literal scanner already keeps the canonical-URL invariant the new pass must preserve: matched entries emit `source.ct_url(slug)` from the static `SOURCES` table, never a string from the file                                                                                                      | tested   | Code inspection: `crates/plugins/discovery/proxmox-helper-scripts/src/discovery.rs` (`parse_phs_scripts` pushes `script_url: source.ct_url(slug)`; doc comment: "Returned `script_url`s are normalised to the matched source's canonical raw form")                                                                                                                                                                                                 |
| A13 | The canonical base forms must include `PhsSource.scripts_root`: `ct_prefix()`/`ct_prefix_alt()` insert `path_root()` before `ct/`, and the upstream migrator preserves it — it derives the base by stripping only the `/ct/*` tail, so a `scripts_root` source migrates to a base carrying that segment | tested   | Code inspection: `crates/plugins/discovery/proxmox-helper-scripts/src/discovery.rs` (`SOURCES` entry `worried-networking/uptrakit` with `scripts_root: "scripts/pvehs"`; `ct_prefix()` formats `…/{branch}/{path_root}ct/`) + probe: `gh api repos/community-scripts/core/contents/core/core.func` → `migrate_update_entrypoint`, line 302 `base="${legacy%/ct/*}"`, doc comment "preserves the exact script base URL the container was built from" |
| A14 | One report can carry several results for one `plugin_type`, so the dedup evaluation needs error precedence: the controller assigns one `DiscoveryPluginAssignment` per enabled plugin config, and pagination fan-out clones `error` into each chunk                                                     | tested   | Code inspection: `crates/ui/web-api/src/routes/service_ws/handler/discovery.rs` (`for cfg in configs { plugins.push(DiscoveryPluginAssignment { plugin_config_id: Some(cfg.id), … }) }`) + `crates/shared/wire/src/paginate.rs` (`normalize` chunks with `error: error.clone()`) + `crates/shared/wire/src/payloads.rs` (`DiscoveryPluginResult` distinguishes same-type entries only by `plugin_config_id`)                                        |
| D1  | Sudo mechanism choice                                                                                                                                                                                                                                                                                   | gated    | Gate `uptrakit-zg190`, resolved B                                                                                                                                                                                                                                                                                                                                                                                                                   |
| D2  | Operator-visibility choice                                                                                                                                                                                                                                                                              | gated    | Gate `uptrakit-ef9y9`, resolved A                                                                                                                                                                                                                                                                                                                                                                                                                   |

## Dependencies

- New external dependencies: none. All work uses existing workspace crates
  (`uptrakit-plugin-infrastructure-core`, notifications delivery crate,
  `uptrakit-web-api-types`).
- Cross-cycle predecessors: none wired as hard blocks. The sweep found five
  overlapping open cycles; every overlap is additive (new enum variants, new
  functions, new declarations — no shared decision, no needed landed
  implementation), and this spec fixes a live P1 regression that must not
  queue behind unstarted plans. Soft relations (`bd dep relate`) recorded to:
  - `uptrakit-16t6y` — PVEHS addons epic; same PHS plugin files
    (`discovery.rs`, `plugin.rs`, sudo declarations).
  - `uptrakit-spec-2026-08-19-phs-base-os-compatibility` — same PHS parse
    area, adds its own `NotificationEventType` variant, same notification
    docs.
  - `uptrakit-spec-2026-08-19-tag-series-version-handling` — in-progress PHS
    plugin changes plus a `discovery_override_conflict` notification event.
  - `uptrakit-spec-2026-08-24-async-op-failure-surface` — touches the same
    service-WS discovery handler and autodiscovery queries; its
    `host_discovery_failures` table is the persistence path this spec's gate
    rejected (complementary, not conflicting).
  - `uptrakit-spec-2026-08-12-network-timeout-safety` — its M2 plan renders
    sudoers `TIMEOUT=` per entry; this spec only adds one more
    `SudoCommandEntry` declaration.

## Deferred

- `uptrakit-def-phs-transient-read-race` — investigate the one-off transient
  PHS read errors on old-format hosts (read racing a container update
  rewriting `/usr/bin/update`). Activation: recurrence above one-off
  frequency on any host.

## Success criteria

- New-format `0711` hosts (`paperless`, `n8n`) discover their PHS main
  application again: after one discovery cycle the host carries the PHS item
  and the cycle logs no PHS error.
- Old-format hosts keep discovering exactly as before; no sudo round-trip on
  the unprivileged-readable path.
- A `/usr/bin/update` whose `COMMUNITY_SCRIPTS_URL` base is not in `SOURCES`
  yields no discovery (allowlist enforced), with the existing debug log.
- A present-but-unreadable update script (privileged read also failing)
  produces one `discovery_failed` notification per persistent condition per
  `(host, plugin type)` — not one per cycle — and the warning log stays.
- Tests cover: new-format parse (live-shape fixture), old-format parse
  (regression), non-literal/metacharacter export rejection, unknown-base
  rejection, unprivileged→privileged read fallback (executor fixtures),
  privileged-read failure → error, notification dedup (emit on first
  failure of an episode, suppress repeats including a changed message,
  clear on success, re-emit on recurrence after a healthy cycle,
  final-page-only evaluation, error precedence when one report carries an
  error entry and a same-type success entry — no clear, no re-emit),
  scripts_root base matching (the `worried-networking/uptrakit` PVEHS base
  with `scripts/pvehs` matches; a hand-composed owner/repo/branch-only
  base must not be the comparison form).
- Quality gates pass; regenerated OpenAPI artifacts committed; `zola check`
  clean for the end-user doc change.
