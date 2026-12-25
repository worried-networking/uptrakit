# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.0.8](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-v0.0.7...uptrakit-agent-v0.0.8) - 2026-12-25

### Added

- version-gated sudoers TIMEOUT= backstop and connect-time drift self-verification

### Fixed

- *(proxmox-helper-scripts)* exit 3 when the version helper cannot tell
- *(command,ssh,agent)* give the whole group the kill grace
- *(command,ssh,agent)* close kill-path and sudoers drift gaps
- close verify gaps in the M2 kill layer and reflow its docs
- *(agent-core)* read the output of a batch update while it runs
- *(agent-core)* decide sudo grants as sudo does and report a refused helper
- *(agent-core)* let the last sudoers line decide in the drift check
- *(agent-core)* match only whole commands in the sudoers drift check
- *(command)* bound the whole command by its deadline
- *(plugins)* keep an unkillable command typed and check the runas user
- *(agent-core)* budget every interactive-path update command and pin the refusal warning
- update commands hit their own deadline before the outer pipeline wrap
- *(agent-core)* forward stdio tunnel and interactive methods through update executors

### Other

- update Cargo.lock dependencies
- *(agent-runtime)* pin sudoers drift sources, warn level and grant lines
- *(agent-runtime)* drive connect-time sudoers drift through an injectable source seam
- *(agent-runtime)* tighten drift fakes and reuse ResolvedSudoCommand::from_entry
- *(agent-runtime)* cover sudoers drift check, backstop threading and sudoers matching
- *(agent-core)* cover escaped characters in sudoers patterns
- *(agent-core)* parse sudoers wildcard patterns through FromStr
- *(agent-core)* cover a digest before another command and a negated set with a bracket
- *(agent-core)* cover set ranges, partial timeouts and the comparison limit
- *(agent-core)* cover a sudoers list whose last command has its own tags
- *(command)* pin the normal exit of a provisioning command
- *(agent-core)* share the sleeping executor stub and pin the boundary with a literal
- *(agent-core)* pin outer-wrap padding, deadline base and budget refusal at every call site
- *(agent-core)* pin sudoers grant paths, verify matching and stdin handling
- *(command)* drop the tracker id and the update-timeout alias from decorator docs

## [0.0.7](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-v0.0.6...uptrakit-agent-v0.0.7) - 2026-12-13

### Added

- *(agent)* item-set-aware dedup guard and abort backstop for background operations
- ban direct reqwest client construction via clippy disallowed-methods
- *(agent-core)* 300s deadline on lifecycle hook execution
- *(agent-core)* operation deadlines for version check, discovery, and config tests
- *(command)* default 600s command timeout with in-executor deadline and update-budget forwarding

### Fixed

- *(shared)* explicit redirect policies and agent-core SSRF resolver

### Other

- bump Rust toolchain from 1.97.0 to 1.100.1
- *(hooks)* require lifecycle hooks route via CommandExecutor

## [0.0.6](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-v0.0.5...uptrakit-agent-v0.0.6) - 2026-08-18

### Added

- *(agent)* expose bootstrap-host subcommand on the agent binary
- *(agent-runtime)* add bootstrap-host maintenance subcommand
- *(agent-core)* add sudoers provisioning module with validated activation

### Other

- *(agent-core)* tidy the moved sudoers module and CT provisioning

## [0.0.5](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-v0.0.4...uptrakit-agent-v0.0.5) - 2026-08-13

### Added

- *(backoff)* [**breaking**] rewrite API with consuming guard pattern

### Fixed

- *(build-info)* align --version with binary crate via build_info! macro
- *(agent-runtime)* resolve interactive channels in the event loop select
- *(agent-core)* interactive updates return immediately; UpdateStarted carries dispatch intent
- *(agent-core)* bound and group-kill interactive PTY child on cancellation
- *(agent-core)* PTY promotion targets only the update command via update_exec_runtime seam

### Other

- *(plugins)* [**breaking**] plugin type IDs adopt dot-separated kebab-case grammar
- *(plugins)* sweep stray plugin type IDs in Rust comments
- *(agent-core)* deadlock and PTY-targeting regressions with stub lifecycle-hook plugin
- *(agent-core)* migrate version_check retry to backon
- *(backoff)* [**breaking**] drop AttemptGuard, ship plain methods

## [0.0.4](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-v0.0.3...uptrakit-agent-v0.0.4) - 2026-06-04

### Added

- *(task-18)* wire UptrakitSelfUpdatePlugin into controller-standalone registry
- *(agent)* early result channel for resumable updates; try_recv drain in Completed handler
- *(audit)* emit semantic mutation audit events
- *(updates)* make restart recovery owner-aware
- *(controller-runtime)* wire embedded-ssh-agent into controller migration and runtime
- *(scheduler-runtime)* complete engine merge — delete scheduler-engine crate
- *(agent-core)* PipelineResult, move post-hooks out of pipeline, resumable branch in execute_update
- *(plugins)* update all UpdateExecutor impls to return ExecuteUpdateResult
- *(wire)* add resumable to UpdateResultPayload, not_ready to VersionCheckResult
- add agent-side host feature probing and expose in REST API
- *(agent)* handle config test requests on local and SSH agents
- *(controller)* add embedded agent with machine-id-based coexistence
- *(agent)* execute lifecycle hook plugins in update pipeline
- *(display-version)* surface human-readable version labels from plugins
- *(infra-core)* add #[non_exhaustive] to public plugin structs with constructors
- *(wire)* confirm interactive PTY flag from agent in UpdateStartedPayload
- *(agent-core)* implement ForwardingInteractiveExecutor in execute_update_interactive
- *(agent-ssh)* advertise InteractiveUpdates and handle UpdateStdinData
- *(agent-core)* add interactive update execution support
- *(wire)* add interactive updates wire protocol types
- *(service-sdk)* add send_auto_paginate for transparent pagination
- *(logging)* add debug/info/trace logs to scheduler, version check, and extension dispatch
- *(agent-core)* add retry logic for transient version check errors
- instrument new code from main (extensions, SSE, event system, agent-core)
- *(agent-core)* add #[instrument] spans to version check and update flows
- *(agent)* add attestation gate before plugin execute_update
- *(security)* add per-hook timeout and audit logging (ATK-17 Phase 1)
- *(agent-core)* handle batch host package updates
- *(wire)* add batch host package update messages and version check routing fields
- add UpdateCategory enum, wire protocol field, and plugin interface
- *(agent-core)* skip discovery for incompatible plugins
- *(agent-core)* extract start_update() from handle_execute_update()
- *(agent-core)* add keep_alive RAII handle vec to ConnectionContext
- *(plugins)* add host compatibility detection and lifecycle hooks
- *(controller)* synthesize GitHub/APT configs from PHS discovery
- *(agent-core)* add ConnectionContext for SSH Docker host injection
- *(logging)* add verbosity flags and structured log instrumentation
- *(autodiscovery)* implement software autodiscovery feature
- *(agent-ssh)* implement version check and update execution over SSH

### Fixed

- *(audit-v2)* add correlation_id: None to existing AuditEventPayload literals
- *(release-plz)* pin explicit versions, drop workspace.package.version, silence debug logs
- *(clippy)* remediate new lint violations (panic, silent-failure, unsafe)
- *(agent)* early payload to_version=None; early_sent comments; SSH forwarder error break
- *(ci)* resolve all backend-lint, frontend, semantic-boundary, markdown, and edition CI failures
- *(audit)* type runtime audit emitter actions
- *(audit)* align action taxonomy with the semantic audit contract
- *(infra)* address verify-pass findings in agent-skills-a-infra
- *(agent-core)* silence RouterOsHostRuntime::executor() noise on cross-OS hosts
- replace #[cfg(not(feature))] with additive feature patterns
- *(wire)* add Other(String) catch-all to UpdateFinalStatus and DisconnectReason, Other{raw} to HookCommand for rolling-upgrade safety
- *(interactive)* stop controller from appending \n to PTY output chunks
- *(agent)* run long operations in background to prevent WS write timeouts
- *(errors)* remove #[from] on variants that have paired impl_report_conversion!
- *(agent-core)* add compute-only run_* functions for background spawning
- *(security)* disable HTTP redirect following on outbound clients (ATK-07/ATK-12)
- *(agent-core)* warn-and-skip unknown HookCommand variant
- *(shared-types)* add Other(String) catch-all to BatchStatus and UpdateCategory
- *(agent-core)* send UpdateResult via send() to prevent silent drop
- *(agent-core)* avoid double 'install command failed:' prefix in update errors
- *(agent-core)* improve update failure logging and output capture

### Other

- update Cargo.lock dependencies
- release
- *(agent-core)* public functions accept Arc<dyn HostRuntime> instead of Arc<dyn CommandExecutor>
- release
- *(release-plz)* unblock PR creation via git_only baseline
- *(workspace)* rename uptrakit-internal-wire to uptrakit-wire
- *(release)* per-binary releases and publish hygiene
- Extract shared agent runtime
- *(agent-core)* update.rs accepts Arc<dyn HostRuntime> instead of Arc<dyn CommandExecutor>
- *(agent-core)* version_check accepts Arc<dyn HostRuntime> instead of Arc<dyn CommandExecutor>
- *(agent-core)* update module doc comment to reflect resumable post-hook scheduling
- Implement Track C semantic boundary gate
- isolate plugin boundaries in track a
- *(agent-core)* cover public batch_check_versions factory path
- *(agent-core)* align batch CI cache key and document test preconditions
- *(agent-core)* add batch failure-path coverage and CI workflow
- Add MockTransport regressions and downstream compile gate
- replace PluginType enum with PluginTypeId newtype
- migrate all call sites to catalog/descriptor model
- *(types)* add foundation types for plugin framework redesign
- *(codereview)* update shared library review findings
- *(codereview)* refresh Rust backend review files
- *(agent-core)* move host_info to shared agent-core crate
- *(wire,agent-core)* introduce ServiceTransport trait for transport abstraction
- extract helpers to reduce cyclomatic complexity (fixes 6,7,9,10)
- *(agent-core)* extract hook execution phase helper from execute_update
- *(agent-core)* extract batch grouping and execution from batch_check_versions
- update registry and consumers to use PluginBase + subtrait accessors
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- remove fixed issues from all CODEREVIEW.md files
- *(agent-core)* extract run_with_retry helper, remove retry duplication
- update plugins, agents, scheduler for unified tracking
- *(wire)* fix event loop starvation, unify Duration types, split wire lib.rs into modules
- strike through fixed CODEREVIEW entries from top-5 fix session
- merge 2026-03-06 parallel review findings into CODEREVIEW.md files
- update CODEREVIEW files to reflect fixed issues
- *(agent-core)* add unit tests for batch_host_package_update_inner and run_check_versions
- *(agent-core)* improve tracing instrumentation for updates and version checks
- add cargo-llvm-cov test coverage analysis to CODEREVIEW.md files
- update security architecture, AGENTS and CODEREVIEW files
- fmt
- remove resolved issues from CODEREVIEW.md files
- *(agent-core)* scope RefreshPackageIndex to fetch groups only
- *(agent-core)* use batch version check in handle_check_versions
- *(codereview)* update backend code review findings
- migrate internal path deps to workspace = true
- *(codereview)* add tests, consistency, maintainability, and database dimensions to all per-crate reviews
- update tests across crates for digest-based docker tracking
- document non_exhaustive, HTTP timeouts, and parking_lot; clarify start_paused rule
- *(types,wire,web-api-types)* add #[non_exhaustive] to public enums and update match arms
- *(plugins)* make all plugin new() async, remove block_on() panic
- *(agent-core)* simplify ConnectionContext after StdioTunnel
- *(codereview)* remove fixed and accepted issues from codereview files
- *(codereview)* comprehensive backend code review across 6 dimensions
- apply cargo fmt to all changed files
- *(docker-plugin)* feature-gate bollard behind `daemon`, switch to aws-lc-rs
- *(cargo)* add workspace lints and consolidate inline dependencies
- apply cargo fmt across workspace
- *(plugins)* rename crate packages to encode category
- *(types)* rename PluginType variants and string representations
- *(deps)* promote plugin-core, plugin-registry, and command to workspace deps
- *(github)* owner/repo → package_identifier; fetch_releases only
- *(agent-core)* update version check and update to use role-based plugin assignments
- update documentation for plugin architecture
- *(wire)* rename provider_type/provider_config to plugin_type/plugin_config
- rename providers to plugins throughout the codebase
- apply cargo fmt to entire workspace

## [0.0.3](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-v0.0.2...uptrakit-agent-v0.0.3) - 2026-05-18

### Added

- *(controller-runtime)* wire embedded-ssh-agent into controller migration and runtime
- *(scheduler-runtime)* complete engine merge — delete scheduler-engine crate
- *(task-18)* wire UptrakitSelfUpdatePlugin into controller-standalone registry
- *(agent)* early result channel for resumable updates; try_recv drain in Completed handler
- *(agent-core)* PipelineResult, move post-hooks out of pipeline, resumable branch in execute_update
- *(plugins)* update all UpdateExecutor impls to return ExecuteUpdateResult
- *(wire)* add resumable to UpdateResultPayload, not_ready to VersionCheckResult
- add agent-side host feature probing and expose in REST API
- *(agent)* handle config test requests on local and SSH agents
- *(controller)* add embedded agent with machine-id-based coexistence
- *(agent)* execute lifecycle hook plugins in update pipeline
- *(display-version)* surface human-readable version labels from plugins
- *(infra-core)* add #[non_exhaustive] to public plugin structs with constructors
- *(wire)* confirm interactive PTY flag from agent in UpdateStartedPayload
- *(agent-core)* implement ForwardingInteractiveExecutor in execute_update_interactive
- *(agent-ssh)* advertise InteractiveUpdates and handle UpdateStdinData
- *(agent-core)* add interactive update execution support
- *(wire)* add interactive updates wire protocol types
- *(service-sdk)* add send_auto_paginate for transparent pagination
- *(logging)* add debug/info/trace logs to scheduler, version check, and extension dispatch
- *(agent-core)* add retry logic for transient version check errors
- instrument new code from main (extensions, SSE, event system, agent-core)
- *(agent-core)* add #[instrument] spans to version check and update flows
- *(agent)* add attestation gate before plugin execute_update
- *(security)* add per-hook timeout and audit logging (ATK-17 Phase 1)
- *(agent-core)* handle batch host package updates
- *(wire)* add batch host package update messages and version check routing fields
- add UpdateCategory enum, wire protocol field, and plugin interface
- *(agent-core)* skip discovery for incompatible plugins
- *(agent-core)* extract start_update() from handle_execute_update()
- *(agent-core)* add keep_alive RAII handle vec to ConnectionContext
- *(plugins)* add host compatibility detection and lifecycle hooks
- *(controller)* synthesize GitHub/APT configs from PHS discovery
- *(agent-core)* add ConnectionContext for SSH Docker host injection
- *(logging)* add verbosity flags and structured log instrumentation
- *(autodiscovery)* implement software autodiscovery feature
- *(agent-ssh)* implement version check and update execution over SSH

### Fixed

- *(cli)* update stale --tofu references to --tofu-insecure in agent/agent-ssh/scheduler tests
- *(audit-v2)* add correlation_id: None to existing AuditEventPayload literals
- *(infra)* address verify-pass findings in agent-skills-a-infra
- *(agent-core)* silence RouterOsHostRuntime::executor() noise on cross-OS hosts
- *(release-plz)* pin explicit versions, drop workspace.package.version, silence debug logs
- *(clippy)* remediate new lint violations (panic, silent-failure, unsafe)
- *(agent)* early payload to_version=None; early_sent comments; SSH forwarder error break
- *(ci)* resolve all backend-lint, frontend, semantic-boundary, markdown, and edition CI failures
- replace #[cfg(not(feature))] with additive feature patterns
- *(wire)* add Other(String) catch-all to UpdateFinalStatus and DisconnectReason, Other{raw} to HookCommand for rolling-upgrade safety
- *(interactive)* stop controller from appending \n to PTY output chunks
- *(agent)* run long operations in background to prevent WS write timeouts
- *(errors)* remove #[from] on variants that have paired impl_report_conversion!
- *(agent-core)* add compute-only run_* functions for background spawning
- *(security)* disable HTTP redirect following on outbound clients (ATK-07/ATK-12)
- *(agent-core)* warn-and-skip unknown HookCommand variant
- *(shared-types)* add Other(String) catch-all to BatchStatus and UpdateCategory
- *(agent-core)* send UpdateResult via send() to prevent silent drop
- *(agent-core)* avoid double 'install command failed:' prefix in update errors
- *(agent-core)* improve update failure logging and output capture

### Other

- *(agent)* migrate AgentHandler to dyn ServiceTransport
- *(agent-core)* public functions accept Arc<dyn HostRuntime> instead of Arc<dyn CommandExecutor>
- *(agent-core)* update.rs accepts Arc<dyn HostRuntime> instead of Arc<dyn CommandExecutor>
- *(agent-core)* version_check accepts Arc<dyn HostRuntime> instead of Arc<dyn CommandExecutor>
- *(agent-core)* update module doc comment to reflect resumable post-hook scheduling
- *(release-plz)* unblock PR creation via git_only baseline
- *(workspace)* rename uptrakit-internal-wire to uptrakit-wire
- Implement Track C semantic boundary gate
- isolate plugin boundaries in track a
- *(agent-core)* cover public batch_check_versions factory path
- *(agent-core)* align batch CI cache key and document test preconditions
- *(agent-core)* add batch failure-path coverage and CI workflow
- Add MockTransport regressions and downstream compile gate
- replace PluginType enum with PluginTypeId newtype
- migrate all call sites to catalog/descriptor model
- *(types)* add foundation types for plugin framework redesign
- *(codereview)* update shared library review findings
- *(codereview)* refresh Rust backend review files
- *(agent-core)* move host_info to shared agent-core crate
- *(wire,agent-core)* introduce ServiceTransport trait for transport abstraction
- extract helpers to reduce cyclomatic complexity (fixes 6,7,9,10)
- *(agent-core)* extract hook execution phase helper from execute_update
- *(agent-core)* extract batch grouping and execution from batch_check_versions
- update registry and consumers to use PluginBase + subtrait accessors
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- remove fixed issues from all CODEREVIEW.md files
- *(agent-core)* extract run_with_retry helper, remove retry duplication
- update plugins, agents, scheduler for unified tracking
- *(wire)* fix event loop starvation, unify Duration types, split wire lib.rs into modules
- strike through fixed CODEREVIEW entries from top-5 fix session
- merge 2026-03-06 parallel review findings into CODEREVIEW.md files
- update CODEREVIEW files to reflect fixed issues
- *(agent-core)* add unit tests for batch_host_package_update_inner and run_check_versions
- *(agent-core)* improve tracing instrumentation for updates and version checks
- add cargo-llvm-cov test coverage analysis to CODEREVIEW.md files
- update security architecture, AGENTS and CODEREVIEW files
- fmt
- remove resolved issues from CODEREVIEW.md files
- *(agent-core)* scope RefreshPackageIndex to fetch groups only
- *(agent-core)* use batch version check in handle_check_versions
- *(codereview)* update backend code review findings
- migrate internal path deps to workspace = true
- *(codereview)* add tests, consistency, maintainability, and database dimensions to all per-crate reviews
- update tests across crates for digest-based docker tracking
- document non_exhaustive, HTTP timeouts, and parking_lot; clarify start_paused rule
- *(types,wire,web-api-types)* add #[non_exhaustive] to public enums and update match arms
- *(plugins)* make all plugin new() async, remove block_on() panic
- *(agent-core)* simplify ConnectionContext after StdioTunnel
- *(codereview)* remove fixed and accepted issues from codereview files
- *(codereview)* comprehensive backend code review across 6 dimensions
- apply cargo fmt to all changed files
- *(docker-plugin)* feature-gate bollard behind `daemon`, switch to aws-lc-rs
- *(cargo)* add workspace lints and consolidate inline dependencies
- apply cargo fmt across workspace
- *(plugins)* rename crate packages to encode category
- *(types)* rename PluginType variants and string representations
- *(deps)* promote plugin-core, plugin-registry, and command to workspace deps
- *(github)* owner/repo → package_identifier; fetch_releases only
- *(agent-core)* update version check and update to use role-based plugin assignments
- update documentation for plugin architecture
- *(wire)* rename provider_type/provider_config to plugin_type/plugin_config
- rename providers to plugins throughout the codebase
- apply cargo fmt to entire workspace

## [0.0.2](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-v0.0.1...uptrakit-agent-v0.0.2) - 2026-05-05

### Added

- *(task-18)* wire UptrakitSelfUpdatePlugin into controller-standalone registry
- *(agent)* early result channel for resumable updates; try_recv drain in Completed handler
- *(agent-core)* PipelineResult, move post-hooks out of pipeline, resumable branch in execute_update
- *(plugins)* update all UpdateExecutor impls to return ExecuteUpdateResult
- *(wire)* add resumable to UpdateResultPayload, not_ready to VersionCheckResult
- add agent-side host feature probing and expose in REST API
- *(agent)* handle config test requests on local and SSH agents
- *(controller)* add embedded agent with machine-id-based coexistence
- *(agent)* execute lifecycle hook plugins in update pipeline
- *(display-version)* surface human-readable version labels from plugins
- *(infra-core)* add #[non_exhaustive] to public plugin structs with constructors
- *(wire)* confirm interactive PTY flag from agent in UpdateStartedPayload
- *(agent-core)* implement ForwardingInteractiveExecutor in execute_update_interactive
- *(agent-ssh)* advertise InteractiveUpdates and handle UpdateStdinData
- *(agent-core)* add interactive update execution support
- *(wire)* add interactive updates wire protocol types
- *(service-sdk)* add send_auto_paginate for transparent pagination
- *(logging)* add debug/info/trace logs to scheduler, version check, and extension dispatch
- *(agent-core)* add retry logic for transient version check errors
- instrument new code from main (extensions, SSE, event system, agent-core)
- *(agent-core)* add #[instrument] spans to version check and update flows
- *(agent)* add attestation gate before plugin execute_update
- *(security)* add per-hook timeout and audit logging (ATK-17 Phase 1)
- *(agent-core)* handle batch host package updates
- *(wire)* add batch host package update messages and version check routing fields
- add UpdateCategory enum, wire protocol field, and plugin interface
- *(agent-core)* skip discovery for incompatible plugins
- *(agent-core)* extract start_update() from handle_execute_update()
- *(agent-core)* add keep_alive RAII handle vec to ConnectionContext
- *(plugins)* add host compatibility detection and lifecycle hooks
- *(controller)* synthesize GitHub/APT configs from PHS discovery
- *(agent-core)* add ConnectionContext for SSH Docker host injection
- *(logging)* add verbosity flags and structured log instrumentation
- *(autodiscovery)* implement software autodiscovery feature
- *(agent-ssh)* implement version check and update execution over SSH

### Fixed

- *(release-plz)* pin explicit versions, drop workspace.package.version, silence debug logs
- *(clippy)* remediate new lint violations (panic, silent-failure, unsafe)
- *(agent)* early payload to_version=None; early_sent comments; SSH forwarder error break
- *(ci)* resolve all backend-lint, frontend, semantic-boundary, markdown, and edition CI failures
- replace #[cfg(not(feature))] with additive feature patterns
- *(wire)* add Other(String) catch-all to UpdateFinalStatus and DisconnectReason, Other{raw} to HookCommand for rolling-upgrade safety
- *(interactive)* stop controller from appending \n to PTY output chunks
- *(agent)* run long operations in background to prevent WS write timeouts
- *(errors)* remove #[from] on variants that have paired impl_report_conversion!
- *(agent-core)* add compute-only run_* functions for background spawning
- *(security)* disable HTTP redirect following on outbound clients (ATK-07/ATK-12)
- *(agent-core)* warn-and-skip unknown HookCommand variant
- *(shared-types)* add Other(String) catch-all to BatchStatus and UpdateCategory
- *(agent-core)* send UpdateResult via send() to prevent silent drop
- *(agent-core)* avoid double 'install command failed:' prefix in update errors
- *(agent-core)* improve update failure logging and output capture

### Other

- update Cargo.lock dependencies
- *(agent-core)* update module doc comment to reflect resumable post-hook scheduling
- *(release-plz)* unblock PR creation via git_only baseline
- *(workspace)* rename uptrakit-internal-wire to uptrakit-wire
- Implement Track C semantic boundary gate
- isolate plugin boundaries in track a
- *(agent-core)* cover public batch_check_versions factory path
- *(agent-core)* align batch CI cache key and document test preconditions
- *(agent-core)* add batch failure-path coverage and CI workflow
- Add MockTransport regressions and downstream compile gate
- replace PluginType enum with PluginTypeId newtype
- migrate all call sites to catalog/descriptor model
- *(types)* add foundation types for plugin framework redesign
- *(codereview)* update shared library review findings
- *(codereview)* refresh Rust backend review files
- *(agent-core)* move host_info to shared agent-core crate
- *(wire,agent-core)* introduce ServiceTransport trait for transport abstraction
- extract helpers to reduce cyclomatic complexity (fixes 6,7,9,10)
- *(agent-core)* extract hook execution phase helper from execute_update
- *(agent-core)* extract batch grouping and execution from batch_check_versions
- update registry and consumers to use PluginBase + subtrait accessors
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- remove fixed issues from all CODEREVIEW.md files
- *(agent-core)* extract run_with_retry helper, remove retry duplication
- update plugins, agents, scheduler for unified tracking
- *(wire)* fix event loop starvation, unify Duration types, split wire lib.rs into modules
- strike through fixed CODEREVIEW entries from top-5 fix session
- merge 2026-03-06 parallel review findings into CODEREVIEW.md files
- update CODEREVIEW files to reflect fixed issues
- *(agent-core)* add unit tests for batch_host_package_update_inner and run_check_versions
- *(agent-core)* improve tracing instrumentation for updates and version checks
- add cargo-llvm-cov test coverage analysis to CODEREVIEW.md files
- update security architecture, AGENTS and CODEREVIEW files
- fmt
- remove resolved issues from CODEREVIEW.md files
- *(agent-core)* scope RefreshPackageIndex to fetch groups only
- *(agent-core)* use batch version check in handle_check_versions
- *(codereview)* update backend code review findings
- migrate internal path deps to workspace = true
- *(codereview)* add tests, consistency, maintainability, and database dimensions to all per-crate reviews
- update tests across crates for digest-based docker tracking
- document non_exhaustive, HTTP timeouts, and parking_lot; clarify start_paused rule
- *(types,wire,web-api-types)* add #[non_exhaustive] to public enums and update match arms
- *(plugins)* make all plugin new() async, remove block_on() panic
- *(agent-core)* simplify ConnectionContext after StdioTunnel
- *(codereview)* remove fixed and accepted issues from codereview files
- *(codereview)* comprehensive backend code review across 6 dimensions
- apply cargo fmt to all changed files
- *(docker-plugin)* feature-gate bollard behind `daemon`, switch to aws-lc-rs
- *(cargo)* add workspace lints and consolidate inline dependencies
- apply cargo fmt across workspace
- *(plugins)* rename crate packages to encode category
- *(types)* rename PluginType variants and string representations
- *(deps)* promote plugin-core, plugin-registry, and command to workspace deps
- *(github)* owner/repo → package_identifier; fetch_releases only
- *(agent-core)* update version check and update to use role-based plugin assignments
- update documentation for plugin architecture
- *(wire)* rename provider_type/provider_config to plugin_type/plugin_config
- rename providers to plugins throughout the codebase
- apply cargo fmt to entire workspace

## [0.0.1](https://github.com/worried-networking/uptrakit/releases/tag/uptrakit-agent-v0.0.1) - 2026-04-27

### Added

- *(audit)* emit semantic mutation audit events
- add agent-side host feature probing and expose in REST API
- *(agent)* handle config test requests on local and SSH agents
- *(agent-ssh)* advertise InteractiveUpdates and handle UpdateStdinData
- *(agent)* advertise InteractiveUpdates and handle UpdateStdinData
- make `interactive` a default feature in binary crates
- propagate zeroconf feature to service binaries
- *(service-sdk)* add send_auto_paginate for transparent pagination
- *(wire)* add agent_host_id to HostInfo; controller uses it as hosts.id
- *(db,sdk)* add service_app_name to enrollment and DB entities
- *(security)* add remote freeze via SetUpdateFreeze wire message (ATK-17 Phase 3)
- *(security)* add agent-side update rate limiting (ATK-17 Phase 2)
- *(agent)* add operator freeze file to halt update execution
- *(agent-core)* handle batch host package updates
- *(agent-ssh)* wrap executors with SudoAwareCommandExecutor and add CLI options
- *(agent-core)* add ConnectionContext for SSH Docker host injection
- *(agent,agent-ssh,mqtt)* handle ServerRestarting with graceful disconnect
- *(logging)* add verbosity flags and structured log instrumentation
- *(autodiscovery)* implement software autodiscovery feature
- *(agent-ssh)* implement version check and update execution over SSH
- *(agent-ssh)* report enrolled SSH hosts to controller on connect
- *(cli)* add unified --version build metadata across binaries
- add Homebrew provider with agent-side latest version checking
- Consolidate LocalProvider/RemoteProvider for all providers
- *(db,enrollment,cli,controller)* encrypt credentials at rest and harden TOFU
- *(wire)* [**breaking**] add application-level replay protection with message sequence numbers
- [**breaking**] support multiple MQTT clients per tenant
- implement graceful shutdown for agent
- *(controller)* implement zero-downtime graceful restart via SO_REUSEPORT
- implement structured update hooks with fail-early shell execution
- implement update communication flow between agent and controller
- add agent version tracking and version check wire protocol
- [**breaking**] add OCSP SHA-1 support, --pki-addr flag, and Nginx OCSP integration test
- [**breaking**] implement CSR-based agent certificate issuance
- add OCSP responder, backend URL setting, and CA certificate extensions
- add Host entity with machine_id-based identity
- *(controller,agent,web)* implement CA key rotation with dual-CA support

### Fixed

- *(ci)* resolve all backend-lint, frontend, semantic-boundary, markdown, and edition CI failures
- *(agent)* add missing uptrakit-audit-log dep to Cargo.toml
- *(tracing)* enable info logging for all uptrakit crates by default
- *(wire)* restore generic Register message for capability negotiation on first connect
- *(wire)* remove obsolete Register sends from agent, agent-ssh, scheduler
- *(agent)* delay initial host reports until settings arrive
- *(agent)* run long operations in background to prevent WS write timeouts
- *(clippy)* resolve pre-existing lint warnings in agent and dispatcher
- *(agent)* emit warning and randomise unknown machine-ID fallback
- *(agent-core)* send UpdateResult via send() to prevent silent drop
- frontend accessibility, security, and UX improvements with expanded tests
- resolve remaining codereview issues with ping interval, retry, and auto-refresh
- resolve top 5 codereview issues across codebase
- resolve top 5 code review findings across 8 crates
- eliminate .expect() calls and improve error chain preservation
- resolve top 5 code review findings across 6 crates
- resolve top 5 code review findings across 8 crates
- resolve top 5 code review findings across 8 crates
- *(controller)* resolve rebase and fix reverse-proxy test AppState init
- *(security)* resolve SEC-01, DIR-01, DB-01 from code review
- *(wire)* add protocol version fields
- *(agent,enrollment,wire)* implement code review fix plans #7-#13
- *(agent)* implement code review fix plans #1-#5
- *(web-api,wire,agent)* eliminate command injection in update hooks
- *(agent)* handle ServerRestarting message during enrollment
- *(agent)* add x509-parser dep for standalone compilation
- fix cert renewal

### Other

- Extract shared agent runtime
- migrate all binaries to TracingBuilder
- *(service-sdk)* document SDK dispatch boundary and silence handler catch-all logs
- *(codereview)* update core runtime binary review findings
- *(codereview)* refresh Rust backend review files
- *(agent-core)* move host_info to shared agent-core crate
- *(wire)* unify Register message across all services; all services declare capabilities on connect
- *(codereview)* extend backend review — 14-dimension analysis (2026-03-15)
- *(core)* tighten pub to pub(crate) in binary crates
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- *(service-sdk)* remove tracing-subscriber, move init_tracing to binaries
- update plugins, agents, scheduler for unified tracking
- *(wire)* fix event loop starvation, unify Duration types, split wire lib.rs into modules
- *(agent)* create command executor once, reuse across handlers
- merge 2026-03-06 parallel review findings into CODEREVIEW.md files
- update security architecture, AGENTS and CODEREVIEW files
- add descriptions to binary crates and remove mqtt publish=false
- fmt
- *(codereview)* update backend code review findings
- migrate internal path deps to workspace = true
- *(codereview)* add tests, consistency, maintainability, and database dimensions to all per-crate reviews
- *(codereview)* comprehensive backend code review across 6 dimensions
- apply cargo fmt to all changed files
- *(service-sdk)* deduplicate resolve_shutdown and init_tracing
- *(cargo)* add workspace lints and consolidate inline dependencies
- apply cargo fmt across workspace
- *(deps)* promote plugin-core, plugin-registry, and command to workspace deps
- update all documentation for capability-based service identity
- *(services)* remove SERVICE_TYPE constant from all service binaries
- update documentation for plugin architecture
- *(service-sdk)* remove init_tracing; move subscriber init to binaries
- remove all fixed findings from CODEREVIEW.md files
- apply cargo fmt to entire workspace
- add comprehensive code review findings
- add comprehensive code review findings
- *(wire)* replace protocol_version with capability-based negotiation
- remove obsolete TESTCOV files
- *(codereview)* resolve all remaining open code review findings
- remove upstream crate tests, add AsyncAPI spec conformance
- apply cargo fmt formatting across workspace
- convert LoopError from struct to thiserror enum with Report<T>
- simplify ServiceHandler trait with #[async_trait]
- consolidate service event loops into SDK-managed callbacks
- refresh TESTCOV.md with cargo-llvm-cov coverage data after rebase
- add unit tests for top 10 uncovered critical paths
- add test coverage analysis (TESTCOV.md) for 16 crates
- consolidate UpdateOutputStream into OutputStreamType and remove ShellType alias
- add CODEREVIEW.md for wire, service-sdk, agent, mqtt, agent-ssh crates
- add extensibility-focused code review findings
- *(deps)* replace workspace-wide tokio full with per-crate minimal features
- remove CODEREVIEW.md files
- *(types)* use Uuid instead of String for all entity ID fields
- inject CommandExecutor into providers for transport-agnostic command dispatch
- *(wire)* replace close reason string constants with CloseReason enum
- cargo fmt
- *(service-sdk)* restructure EnrollmentError into domain sub-enums (SDK-03)
- *(service-sdk)* extract certificate message handlers into CertificateRenewalHandler
- resolve top 5 code review issues across workspace
- *(wire)* decouple host info from enrollment, rename ReportHostInfo to ReportHosts
- *(service-sdk)* add ServiceHandler trait and lifecycle module
- add extensibility-focused code review for all crates
- add CODEREVIEW.md for services, wire, and service-sdk crates
- *(rust)* apply workspace formatting
- unify agent and MQTT service startup flows via shared SDK
- simplify provider interface
- *(provider-registry)* merge create_local/remote_provider into create_provider
- drop hex, urlencoding and open crates
- clean up workspace dependencies
- *(agent,provider-core)* extract command execution into uptrakit-command crate
- *(CODEREVIEW)* remove obsolete codereview files
- *(agent,provider-core)* unify update dispatch through provider registry
- *(agent)* add comprehensive code review with 13 findings and fix plans
- *(wire)* rename agent_ts to service_ts in Ping/Pong payloads
- *(wire)* replace untyped String fields with typed enums
- *(wire)* change ID fields from String to uuid::Uuid
- add impl_report_conversion! macro and replace verbose ReportConversion impls
- enforce rootcause best practices and migrate errors to thiserror
- *(enrollment)* introduce EnrollmentParams to reduce function arguments
- *(agent)* introduce AuthenticatedLoopParams to reduce function arguments
- [**breaking**] unify enrollment, TLS, CA, and CLI into shared enrollment crate
- [**breaking**] enforce rootcause Report<E> error handling across all crates
- update all dependencies to latest versions
- *(directories)* replace AppKind enum with plain &str parameter
- [**breaking**] use cross-platform directories with config/state separation
- [**breaking**] unify agents and MQTT services into single Service entity
- move UUIDv7 generation from agent to controller
- remove unnecessary first CSR generation from enrollment
- extract provider matching into registry crate
- *(agent)* apply cargo fmt formatting
- *(agent)* rework CA bootstrap for --pki-addr without --tofu
- remove stupid remark from agent/--pki-addr
- *(reverse-proxy)* add deployment guides and fix clippy warnings
- *(agent)* rename --trust-first-use to --tofu
- clean up workspace dependency placement
- [**breaking**] remove HTTP server, rework agent bootstrap, add CRL endpoint
- *(agent)* replace unused assignment allow with break-value loop
- *(agent)* replace unwrap with match for tracing directive parse
- Merge branch 'feature/cli-basic'
- oidc and settings
- CRL
- agents cert renewal
- cert revokation
- agent WS enrollment
- add mTLS auth
- agent registration
- initial commit
