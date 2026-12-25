# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.0.6](https://github.com/worried-networking/uptrakit/compare/uptrakit-service-sdk-v0.0.5...uptrakit-service-sdk-v0.0.6) - 2026-12-25

### Added

- version-gated sudoers TIMEOUT= backstop and connect-time drift self-verification

### Fixed

- close verify gaps in the M2 kill layer and reflow its docs

### Other

- *(deps)* update compatible Rust dependencies and migrate rustls builders
- *(agent-core)* pin sudoers grant paths, verify matching and stdin handling
- *(agent-runtime)* tighten drift fakes and reuse ResolvedSudoCommand::from_entry
- *(agent-runtime)* cover sudoers drift check, backstop threading and sudoers matching
- update Cargo.toml dependencies

## [0.0.5](https://github.com/worried-networking/uptrakit/compare/uptrakit-service-sdk-v0.0.4...uptrakit-service-sdk-v0.0.5) - 2026-12-13

### Added

- ban direct reqwest client construction via clippy disallowed-methods
- *(clients)* SSE read-timeout via dedicated stream client; missed-pong disconnect
- *(wire)* accumulate per-plugin discovery outcomes in ReportTracker
- *(wire)* add optional instance_host to ServiceSettingsPayload
- *(plugins)* permissive SSRF mode and validation for custom npm registries
- *(agent)* item-set-aware dedup guard and abort backstop for background operations
- *(types)* [**breaking**] make MaskedEmail construction canonical-only
- *(types)* canonicalizing MaskedEmail parse with typed errors
- *(agent-core)* 300s deadline on lifecycle hook execution
- *(agent-core)* operation deadlines for version check, discovery, and config tests
- *(access)* authorize_target with decision-time host-tag resolution
- *(access)* rule-5b min-1 bound and selector canonicalization
- *(access)* rule-3 selector-capability validation (SelectorAxis, validate_selector_level)
- *(access)* Visibility::from_selectors axis union
- *(access)* TargetRef::HostSoftwareItem and pure Selector::covers matcher
- *(shared-types)* add version_prefix validation module
- *(plugins/uv)* implement discovery and version detection

### Fixed

- *(shared)* explicit redirect policies and agent-core SSRF resolver
- *(plugins/uv)* use dotted-kebab type id and fail loud on parse drift

### Other

- bump Rust toolchain from 1.97.0 to 1.100.1
- update Cargo.toml dependencies

## [0.0.4](https://github.com/worried-networking/uptrakit/compare/uptrakit-service-sdk-v0.0.3...uptrakit-service-sdk-v0.0.4) - 2026-08-18

### Other

- *(tracing-init)* replace service-sdk's copied TracingBuilder with a real dependency
- update Cargo.toml dependencies

## [0.0.3](https://github.com/worried-networking/uptrakit/compare/uptrakit-service-sdk-v0.0.2...uptrakit-service-sdk-v0.0.3) - 2026-08-13

### Added

- *(surfaces)* method on SurfaceActionRequest; proxy stamps effective method; per-field body validation
- *(service-sdk)* add backon dep + reconnect_backoff_builder
- *(backoff)* [**breaking**] rewrite API with consuming guard pattern
- *(service-sdk)* rebind identity on Approved.service_id mismatch
- *(surfaces)* [**breaking**] required_permission becomes required_action, typed and engine-enforced
- *(wire)* AccessInvalidated controller-to-controller cache-flush event
- *(wire)* generated asyncapi.yaml with golden staleness gate
- *(wire)* test-only AsyncAPI 3.0 document generator (spec_gen)
- *(wire)* manual wire-format JsonSchema impls for custom-serde enums
- *(wire)* additive schema feature with JsonSchema derives across wire/shared-types/surfaces
- *(surfaces)* ActionRef two-form reader + method disambiguation on reference nodes
- *(surfaces)* ParamFieldDescriptor + params declarations with wire bounds
- *(web-api)* [**breaking**] remove the access-preset endpoints and consumers
- *(web-api)* emit access.denied audit Events for qualifying denials
- *(web-api)* [**breaking**] users:manage/access:manage split with engine-backed lockout guard
- *(shared-types)* add system.access:manage catalog action
- *(types)* iterate DenyReason via strum::EnumIter in label test
- *(types)* DenyReason::as_str + Display for deny labels
- *(types)* access decision types (TargetRef, Decision, DenyReason, Visibility)
- *(types)* grant patterns with wildcard matching and write-time validity
- *(types)* Action with parse-time matrix rejection, serde, and typed catalog constants
- *(types)* access catalog macro, Resource, and built-in action matrix
- *(types)* access Selector, SelectorSupport, and bounded-size constants
- *(types)* access module scaffold with Verb and kebab-segment grammar
- *(types)* add terminal UpdateStatus::Interrupted (outcome unknown)
- *(web-api)* typed-slot dispatch for InstalledVersionEnricher
- *(plugin-types)* add EnrichInstalledVersion capability
- *(surfaces)* admission rejects provider_invocable under a gated descriptor
- *(surfaces)* (id,method) uniqueness, kind/method matrix, params rules, method-aware reference resolution
- *(surfaces)* add InteractionHttpMethod + http_method on InteractionDescriptor
- *(surfaces)* add provider_invocable opt-in to InteractionDescriptor

### Fixed

- *(service-sdk)* also bound and cancel the WebSocket upgrade in connect_ws
- *(service-sdk)* make enrollment WS waits Ctrl+C-interruptible
- *(wire)* fold $defs before rewrite, guard message-name collisions, sort spec_gen output
- *(wire)* restructure schema_tests for clippy test-lint allowlist, dedupe AttestationStatus wire strings
- *(surfaces)* bound reference-node http_method wire strings (WireValidate invariant)
- *(web-api-types)* emit serde wire strings in ToSchema for catch-all enums
- *(ci)* recognize prefixed raw strings in the no-orphan-modules sanitizer
- *(surfaces)* guard skew on the real descriptor, align the orphaned prepare gate

### Other

- *(service-sdk)* consume uptrakit-zeroconf for browse and contract
- *(service-sdk)* migrate lifecycle backoff to backon; drop Backoff re-export
- *(service-sdk)* acquire UNIX_SIGNAL_TEST_SEM in ws SignalWatcher tests
- *(backoff)* [**breaking**] drop AttemptGuard, ship plain methods
- *(wire)* seal AccessInvalidatedPayload with #[non_exhaustive] + new()
- *(wire)* [**breaking**] remove dev-era deserialize-only serde aliases
- *(wire)* restore autodiscovery wire tests removed with conformance machinery
- *(wire)* retire sample-based AsyncApiSpec conformance machinery
- *(wire)* migrate asyncapi.yaml narrative prose into wire-protocol.md
- *(plugins)* [**breaking**] plugin type IDs adopt dot-separated kebab-case grammar
- *(surfaces)* [**breaking**] delete dead DirectBuiltInApi transport variant
- *(wire)* align asyncapi interactive semantics + document cfg(not) select! exception
- *(wire)* UpdateStarted.interactive carries dispatch intent
- ADR 0020 + glossary + asyncapi notes for service-merge redirect
- *(auth)* [**breaking**] delete the legacy Permission model and its tables
- *(shared-types)* rename AccessPreset to RoleBundle
- *(types)* clarify CatalogEntry constructor-exception citation
- *(plugins)* [**breaking**] delete legacy surface_actions machinery; surfaces: arm is single-source
- *(agent-core)* deadlock and PTY-targeting regressions with stub lifecycle-hook plugin
- slim root AGENTS.md to invariants + pointers; fix stale facts
- *(web-api-types)* guard PluginRole schema drift; point staleness msg to regen-api.sh
- *(surfaces)* pin BuiltIn-kind admission permissiveness for the ADR-0040 gates
- *(surfaces)* split descriptor-gated provider_invocable admission rule
- *(surfaces)* tighten method-model admission tests (raw-json wire path, reserved-key coverage, message substrings)

## [0.0.2](https://github.com/worried-networking/uptrakit/compare/uptrakit-service-sdk-v0.0.1...uptrakit-service-sdk-v0.0.2) - 2026-05-05

### Added

- *(wire)* validate icon names via shared kebab-case validator
- *(surfaces)* add icon field to InteractionDescriptor and validate it
- *(surfaces)* add optional nav_icon field to SurfaceDescriptor with wire validation
- *(wire)* add resumable to UpdateResultPayload, not_ready to VersionCheckResult
- *(task-18)* wire UptrakitSelfUpdatePlugin into controller-standalone registry
- *(types)* add UpdateStatus::AwaitingRestart variant
- *(permissions)* add AccessMcp variant and DB migration
- *(permissions)* wire-safe Other(String) catch-all for unknown variants
- *(surfaces)* add tab_group concept; split Proxmox update-hooks into two surfaces
- *(surfaces)* add validate_icon_name and IconNameError

### Fixed

- *(clippy)* remediate new lint violations (panic, silent-failure, unsafe)
- *(wire)* use MAX_ICON_NAME_LEN constant in oversized icon test cases
- add #[non_exhaustive] to interaction enums; add @container/buttons to workflow trigger

### Other

- *(verify)* post-implementation polish from /verify pass
- *(wire)* add not_ready round-trip test for VersionCheckResult
- *(surfaces)* complete `# Errors` section on validate_for_provider
- *(surfaces)* derive Copy on FrameworkGenerationRange, remove redundant clone

## [0.0.1](https://github.com/worried-networking/uptrakit/releases/tag/uptrakit-service-sdk-v0.0.1) - 2026-04-27

### Added

- port service providers and cli to surface runtime
- add surface wire protocol and service proxy
- *(service-sdk)* add shutdown signal wrappers and exports
- *(service-sdk)* add poll-based SignalWatcher shutdown API
- *(service-sdk)* add TracingBuilder, init_cli_tracing, init_test_tracing
- *(wire,sdk)* add generic service config store messages and ServiceConfigProxy
- *(wire)* send report page limits in service settings
- *(service-sdk)* add mDNS zero-configuration discovery
- *(service-sdk)* add send_auto_paginate for transparent pagination
- *(service-sdk)* persist tenant_id in service.json
- *(service-sdk)* add generic `decrypt_sensitive_params<T>` for ECIES sealed-box decryption
- *(service-sdk)* add ServiceExtensionProxy for service-initiated extension invocations
- *(crypto)* add ECIES sealed-box encryption using P-256 + AES-256-GCM
- *(service-sdk)* add spans to event loop and connection methods
- *(wire)* add TraceContext type for distributed tracing
- *(service-sdk)* add extension request handling to ServiceHandler
- *(db,sdk)* add service_app_name to enrollment and DB entities
- *(service-sdk)* add ShutdownCause enum and update on_shutdown signature
- *(service-sdk)* scope -v verbosity to uptrakit crates only
- *(logging)* add verbosity flags and structured log instrumentation
- add mock feature to openapi-client and CLI integration tests
- *(agent-ssh)* add CLI host management subcommands
- *(cli)* add unified --version build metadata across binaries

### Fixed

- *(ci)* resolve all backend-lint, frontend, semantic-boundary, markdown, and edition CI failures
- *(services)* make surface registration best effort
- resolve remaining task 8 verification blockers
- tighten surface validation and proxy cleanup semantics
- complete transport close-policy overrides and tests
- *(service-sdk)* harden recv error classification pipeline
- *(tracing-init)* warn on invalid RUST_LOG directives; update docs
- *(integration)* align enrollment flow with current services
- stop event loop from blocking on recv when service events are pending
- *(service-sdk)* replace cfg(not(feature)) with unconditional fallback in resolve_connection
- *(service-sdk)* reset reconnect backoff after successful connection
- *(service-sdk)* share SignalWatcher across reconnect iterations
- *(service-sdk)* reconnect on transient network errors instead of crashing
- *(errors)* remove #[from] on variants that have paired impl_report_conversion!
- *(agent-ssh,service-sdk)* defer ExtensionRegister until after capability negotiation
- *(service-sdk,web-api)* add timeout guards to prevent shutdown hangs
- *(service-sdk)* prevent WebSocket write freeze and Ctrl+C unresponsiveness
- *(security)* use TofuVerifier for TOFU CA fetch instead of danger_accept_invalid_certs (ATK-04)
- *(wire)* add Other(String) catch-all to ErrorCode/EnrollmentStatus, mark payload structs #[non_exhaustive]
- *(service-sdk)* use latest in-memory CA cert on every reconnect
- *(service-sdk)* treat empty ca.pem as missing; validate non-empty CA on all write paths
- *(plugins)* add HTTP client timeouts to service-sdk, github, and phs plugins
- *(service-sdk)* retry enrollment on transient network errors
- *(service-sdk,controller)* use Constrained(0) in test CA helpers
- *(service-sdk,web-api)* enforce service_id filter on bearer-token WS lookup
- *(wire)* add Unknown catch-all variant for forward-compatible message deserialization
- remove unapproved .expect() uses and Report::new() violations
- *(wire)* add required protocol_version field to wire envelopes
- *(service-sdk)* replace tick().await with interval_at in ping timer setup
- *(service-sdk)* store enrollment secret as SecretString
- frontend accessibility, security, and UX improvements with expanded tests
- resolve remaining codereview issues with ping interval, retry, and auto-refresh
- resolve top 5 codereview issues across codebase
- resolve top 5 code review findings across directories, openapi-client, CLI, web-api-types, and shared-db
- resolve top 5 code review findings across 8 crates
- resolve top 5 code review findings across 6 crates
- resolve top 5 code review findings across 8 crates
- *(security)* resolve SEC-01, DIR-01, DB-01 from code review

### Other

- *(release)* independent versioning for cli, openapi-client, service-sdk
- *(surfaces)* remove extension-era runtime leftovers
- hide dead extension payload exports
- rename surface runtime capability internals
- remove legacy extension wire messages
- drop service sdk extension shim
- isolate plugin boundaries in track a
- *(platform)* add standalone host adapter seam
- *(service-sdk)* add futures_util::poll recv regression
- Add MockTransport regressions and downstream compile gate
- *(service-sdk)* scaffold mock transport test support
- *(service-sdk)* enforce budget first-exhaustion boundary in event loop
- *(service-sdk)* cover budget reset re-enable path
- *(service-sdk)* cover first budget exhaustion in event loop
- *(service-sdk)* type-erase connection read stream for tests
- enforce default_resolve_shutdown shutdown contract
- *(service-sdk)* make on_shutdown contract normative
- *(service-sdk)* verify close_policy delegates to close_reason_to_policy
- *(service-sdk)* assert reconnect policy for all close reasons
- *(service-sdk)* assert direct cert-expired IO classification
- *(service-sdk)* add recv/transient classification regressions
- *(service-sdk)* remove private rustdoc links in recv docs
- *(service-sdk)* document transport and error-layer contract
- *(service-sdk)* complete transport error contract matrix
- *(service-sdk)* cover phase-1 transport error contract
- *(service-sdk)* extract recv frame classification helper
- extract TracingBuilder into uptrakit-tracing-init crate
- *(service-sdk)* document SDK dispatch boundary and silence handler catch-all logs
- *(codereview)* update shared library review findings
- *(codereview)* refresh Rust backend review files
- *(wire,agent-core)* introduce ServiceTransport trait for transport abstraction
- *(wire,sdk)* remove UpdateCapabilities in favour of Register
- extract helpers to reduce cyclomatic complexity (fixes 2,4,5)
- *(service-sdk)* extract shared types to break lifecycle/event_loop cycle
- *(types)* accept Into<String> in SecretString and MaskedEmail constructors
- *(codereview)* extend backend review — 14-dimension analysis (2026-03-15)
- *(service-sdk)* extract controller message dispatch from run_event_loop
- *(deps)* update Rust dependencies
- *(shared)* tighten pub to pub(crate) in internal shared crates
- *(service-sdk)* non-blocking write path via split WS stream
- *(codereview)* mark fixed issues as resolved in CODEREVIEW files
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- *(service-sdk)* remove tracing-subscriber, move init_tracing to binaries
- update plugins, agents, scheduler for unified tracking
- update CODEREVIEW and documentation for wire refactor
- *(wire)* fix event loop starvation, unify Duration types, split wire lib.rs into modules
- strike through fixed CODEREVIEW entries from top-5 fix session
- merge 2026-03-06 parallel review findings into CODEREVIEW.md files
- *(tracing)* use registry-based subscriber in all binaries
- add cargo-llvm-cov test coverage analysis to CODEREVIEW.md files
- fmt
- *(codereview)* remove fixed issues and add constant-time comparison guidance
- *(codereview)* update backend code review findings
- migrate internal path deps to workspace = true
- *(codereview)* add tests, consistency, maintainability, and database dimensions to all per-crate reviews
- *(codereview)* remove fixed issues, update summaries
- *(service-sdk)* extract Backoff into new uptrakit-backoff crate
- *(codereview)* remove fixed issues from all CODEREVIEW.md files
- document non_exhaustive, HTTP timeouts, and parking_lot; clarify start_paused rule
- *(codereview)* comprehensive backend code review across 6 dimensions
- apply cargo fmt to all changed files
- *(service-sdk)* deduplicate resolve_shutdown and init_tracing
- *(cargo)* add workspace lints and consolidate inline dependencies
- apply cargo fmt across workspace
- update all documentation for capability-based service identity
- *(wire)* replace service_type with capabilities in EnrollPayload
- update documentation for plugin architecture
- *(service-sdk)* remove init_tracing; move subscriber init to binaries
- remove all fixed findings from CODEREVIEW.md files
- apply cargo fmt to entire workspace
- add comprehensive code review findings
- add comprehensive code review findings
- *(wire)* replace protocol_version with capability-based negotiation
- remove obsolete TESTCOV files
- *(codereview)* resolve all remaining open code review findings
- *(codereview)* resolve top 5 open code review findings (round 3)
- replace pause() calls with start_paused = true in all time-dependent tests
- apply cargo fmt formatting across workspace
- convert LoopError from struct to thiserror enum with Report<T>
- simplify ServiceHandler trait with #[async_trait]
- consolidate service event loops into SDK-managed callbacks
- refresh TESTCOV.md with cargo-llvm-cov coverage data after rebase
- add unit tests for next 10 uncovered critical paths
- add unit tests for top 10 uncovered critical paths
- add test coverage analysis (TESTCOV.md) for 16 crates
- cargo fmt + fix clippy await_holding_lock in shared-db test
- add CODEREVIEW.md for wire, service-sdk, agent, mqtt, agent-ssh crates
- add extensibility-focused code review findings
- *(deps)* replace workspace-wide tokio full with per-crate minimal features
- remove CODEREVIEW.md files
- *(types)* use Uuid instead of String for all entity ID fields
- fix top 5 code review issues (SDK-04, CMD-04, PCORE-02, DB-02, controller decomposition)
- *(wire)* replace close reason string constants with CloseReason enum
- cargo fmt
- mark XC-06, PREG-05, WAT-02, WAT-08, WAT-09, DB-05, SDK-03 as FIXED
- *(service-sdk)* restructure EnrollmentError into domain sub-enums (SDK-03)
- *(service-sdk)* extract certificate message handlers into CertificateRenewalHandler
- resolve top 5 code review issues across workspace
- *(wire)* decouple host info from enrollment, rename ReportHostInfo to ReportHosts
- *(service-sdk)* add ServiceHandler trait and lifecycle module
- add extensibility-focused code review for all crates
- add CODEREVIEW.md for services, wire, and service-sdk crates
- replace Result<T, String> in crypto.rs and migrate bail!() codebase-wide
- *(rust)* apply workspace formatting
- unify agent and MQTT service startup flows via shared SDK
