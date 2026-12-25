# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.0.9](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-ssh-v0.0.8...uptrakit-agent-ssh-v0.0.9) - 2026-12-25

### Added

- *(ssh)* interrupt-drain-kill ladder on interactive session deadline
- version-gated sudoers TIMEOUT= backstop and connect-time drift self-verification
- probed remote timeout(1) wrapper for non-privileged commands
- signal-aware exit taxonomy with unkillable-timeout variant

### Fixed

- *(command)* bound the whole command by its deadline
- *(plugins)* keep an unkillable command typed and check the runas user
- *(command,ssh,agent)* give the whole group the kill grace
- *(command,ssh,agent)* close kill-path and sudoers drift gaps
- close verify gaps in the M2 kill layer and reflow its docs
- *(ssh)* bound the deadline interrupt and test the termination ladder
- *(command)* report surviving interactive group members as unkillable; pin signal mappings
- *(agent-core)* read the output of a batch update while it runs
- *(agent-core)* decide sudo grants as sudo does and report a refused helper
- *(agent-core)* let the last sudoers line decide in the drift check
- *(agent-core)* match only whole commands in the sudoers drift check
- *(agent-core)* budget every interactive-path update command and pin the refusal warning
- update commands hit their own deadline before the outer pipeline wrap
- *(agent-core)* forward stdio tunnel and interactive methods through update executors

### Other

- update Cargo.lock dependencies
- *(deps)* update russh to 0.67
- *(ssh)* cover a command that ends without a channel close
- *(ssh)* prove the interrupt write blocked in the bounded-write test
- *(ssh)* pin the deadline drain bound and the bounded interrupt write
- *(agent-runtime)* pin sudoers drift sources, warn level and grant lines
- *(agent-core)* pin sudoers grant paths, verify matching and stdin handling
- *(agent-runtime)* tighten drift fakes and reuse ResolvedSudoCommand::from_entry
- *(agent-runtime)* cover sudoers drift check, backstop threading and sudoers matching
- *(agent-ssh-runtime)* pin exit-1 failure and the forwarded spawn error text
- *(agent-ssh-runtime)* pin output channel forwarding in the generic run function
- *(agent-ssh-runtime)* pin remote output assembly and exec-error mapping
- *(agent-ssh-runtime)* pin timeout wrapper wiring and probe behind test seams
- *(agent-core)* cover escaped characters in sudoers patterns
- *(agent-core)* parse sudoers wildcard patterns through FromStr
- *(agent-core)* cover a digest before another command and a negated set with a bracket
- *(agent-core)* cover set ranges, partial timeouts and the comparison limit
- *(agent-core)* cover a sudoers list whose last command has its own tags
- *(command)* pin the normal exit of a provisioning command
- *(agent-core)* share the sleeping executor stub and pin the boundary with a literal
- *(agent-core)* pin outer-wrap padding, deadline base and budget refusal at every call site
- *(command)* drop the tracker id and the update-timeout alias from decorator docs

## [0.0.8](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-ssh-v0.0.7...uptrakit-agent-ssh-v0.0.8) - 2026-12-13

### Added

- *(ssh)* in-loop command deadline, Eof/ExitSignal handling; retire outer timeout wraps
- *(agent)* item-set-aware dedup guard and abort backstop for background operations
- *(command)* default 600s command timeout with in-executor deadline and update-budget forwarding
- *(agent-ssh)* plumb controller instance host to infra plugin context
- ban direct reqwest client construction via clippy disallowed-methods
- *(agent-core)* 300s deadline on lifecycle hook execution
- *(agent-core)* operation deadlines for version check, discovery, and config tests

### Fixed

- *(clippy)* correct the remaining false builder-limitation rationales
- *(clippy)* replace false builder-limitation rationales with the frozen-migration category
- *(shared)* explicit redirect policies and agent-core SSRF resolver

### Other

- update Cargo.lock dependencies
- *(agent-ssh)* use the ssh-key re-export from russh
- *(deps)* bump russh from 0.63 to 0.65 and russh-sftp from 2 to 4
- *(agent-ssh)* pin stored-key parse and fingerprint fixtures
- *(deps)* bump russh from 0.62 to 0.63
- *(timeouts)* clarify default-deadline semantics in ssh wrapper and wire docs
- *(clippy)* enforce raw-SQL ban via disallowed-methods/macros
- *(tests)* rewrite raw-SQL test probes with sea_query builders
- *(agent-ssh)* document instance host origin and trust level
- *(pve)* fix stale migration wording and dead test arm after cleanup
- *(plugins/proxmox)* collapse ack-marker/operative config-id duality
- *(agent-ssh-runtime)* delete proxmox_host_state via sea_query builder
- bump Rust toolchain from 1.97.0 to 1.100.1
- *(hooks)* require lifecycle hooks route via CommandExecutor

## [0.0.7](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-ssh-v0.0.6...uptrakit-agent-ssh-v0.0.7) - 2026-08-18

### Added

- *(agent-ssh)* wipe proxmox agent-local state on tenant rebind
- *(proxmox)* cluster-scoped credential flow with prove-then-delete legacy migration
- *(agent-ssh)* correlate ReportPluginConfig acks to their originating host
- *(proxmox)* typed credential outcomes surface as bootstrap summary lines
- *(agent-ssh)* read-only probe_host connect phase; provisioning runs once in execute
- *(agent-core)* add sudoers provisioning module with validated activation

### Fixed

- *(agent-ssh)* keep bearer credentials out of traced remote commands
- *(proxmox)* make the tenant-rebind wipe atomic and its test unfiltered
- *(agent-ssh)* document the pending-ack test SQL exception and drop stranded entries
- *(agent-ssh)* pve_setup and configure_sudoers skips are real and independent; single merged sudoers write

### Other

- update Cargo.lock dependencies
- *(agent-ssh)* consume sudoers provisioning from agent-core
- *(agent-ssh)* return Result from the test_db helper
- *(agent-ssh)* make the skip_pve credential-suppression assertion red-able
- *(agent-core)* tidy the moved sudoers module and CT provisioning

## [0.0.6](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-ssh-v0.0.5...uptrakit-agent-ssh-v0.0.6) - 2026-08-13

### Added

- *(surfaces)* [**breaking**] required_permission becomes required_action, typed and engine-enforced
- *(surfaces)* method on SurfaceActionRequest; proxy stamps effective method; per-field body validation
- *(surfaces)* ActionRef two-form reader + method disambiguation on reference nodes
- *(command)* expose child_pid on InteractiveHandle and pub kill_process_group
- *(agent-ssh)* add russh client keepalive (15s/4x)
- *(backoff)* [**breaking**] rewrite API with consuming guard pattern

### Fixed

- *(build-info)* align --version with binary crate via build_info! macro
- *(agent-ssh-runtime)* bound spawned surface tasks with an agent-side timeout backstop
- *(agent-ssh-runtime)* run plugin agent migrations again
- *(agent-ssh)* bridge interactive channels via bounded proxy pairs resolved in the forwarder task
- *(agent-runtime)* resolve interactive channels in the event loop select
- *(update-liveness)* verify-pass fixes for Interrupted terminal handling
- *(agent-ssh)* enforce update timeout on interactive PTY loop
- *(agent-core)* bound and group-kill interactive PTY child on cancellation
- *(agent-core)* interactive updates return immediately; UpdateStarted carries dispatch intent
- *(agent-core)* PTY promotion targets only the update command via update_exec_runtime seam

### Other

- *(db)* convert all bare begin() call sites to begin_immediate()
- *(surfaces)* guard declared required_action values over compiled registrations
- *(plugins)* [**breaking**] plugin type IDs adopt dot-separated kebab-case grammar
- *(agent-ssh-runtime)* [**breaking**] ssh-hosts surface IDs adopt REST-noun convention
- *(agent-ssh-runtime)* refresh ssh-hosts golden fixture for http_method field
- *(agent-ssh)* placement-driven surface assembly from AgentInteraction declarations
- *(agent-ssh)* pin ssh-agent.hosts wire registration as golden fixture
- *(wire)* align asyncapi interactive semantics + document cfg(not) select! exception
- *(plugins)* sweep stray plugin type IDs in Rust comments
- *(agent-core)* deadlock and PTY-targeting regressions with stub lifecycle-hook plugin
- *(agent-core)* migrate version_check retry to backon
- *(backoff)* [**breaking**] drop AttemptGuard, ship plain methods

## [0.0.5](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-ssh-v0.0.4...uptrakit-agent-ssh-v0.0.5) - 2026-06-05

### Fixed

- *(controller-runtime)* register SSH column AAD in Phase 4b, add crypto init to register_agent_ssh

### Other

- *(agent-ssh-runtime)* replace init_db in sync spawn closures with ctx.db.clone()
- *(agent-ssh-runtime)* thread db through bootstrap operations, add BootstrapConnectArgs
- *(agent-ssh-runtime)* thread db through Proxmox bootstrap chain, drop init_db
- *(agent-ssh-runtime)* delete unreachable surface_runtime/ dead-code directory

## [0.0.4](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-ssh-v0.0.3...uptrakit-agent-ssh-v0.0.4) - 2026-06-04

### Added

- *(plugins)* gate instance-scoped plugin construction by snapshot
- *(agent-ssh-runtime)* override service_migrations() on AgentSshHandler; remove transitional free fn
- *(agent-ssh-runtime)* add crypto helpers, AgentSshHandler, AgentSshMode, EciesKeypair, service_migrations()
- *(agent-ssh-runtime)* move db entities, migrations, and SSH logic modules from agent-ssh
- *(agent-ssh-runtime)* expand deps for incoming module migration
- *(agent)* early result channel for resumable updates; try_recv drain in Completed handler
- *(agent-core)* PipelineResult, move post-hooks out of pipeline, resumable branch in execute_update
- *(wire)* add resumable to UpdateResultPayload, not_ready to VersionCheckResult
- *(audit)* emit semantic mutation audit events
- port service providers and cli to surface runtime
- *(updates)* make restart recovery owner-aware
- *(controller-runtime)* wire embedded-ssh-agent into controller migration and runtime
- *(scheduler-runtime)* complete engine merge — delete scheduler-engine crate
- *(task-18)* wire UptrakitSelfUpdatePlugin into controller-standalone registry
- *(plugins)* update all UpdateExecutor impls to return ExecuteUpdateResult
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

- *(agent-ssh-runtime)* add getrandom feature to ssh-key dependency
- *(routeros)* surface check-for-updates errors and propagate channel
- *(verify)* address standards violations found in /verify pass
- *(audit-v2)* add correlation_id: None to existing AuditEventPayload literals
- *(web-api)* use SSH target for remote host display name
- *(agent-ssh-runtime)* report architecture and os_version for RouterOS hosts
- *(agent-ssh-runtime)* make RouterOS bootstrap actually configure the host
- *(agent-ssh-runtime)* support RouterOS SSH bootstrap
- *(agent-ssh-runtime,controller-runtime)* replace allow(unused_mut) with proper idioms
- *(agent-ssh-runtime)* add #[non_exhaustive] to AgentSshMode and SshAgentEvent
- *(release-plz)* pin explicit versions, drop workspace.package.version, silence debug logs
- *(agent)* early payload to_version=None; early_sent comments; SSH forwarder error break
- *(ci)* resolve all backend-lint, frontend, semantic-boundary, markdown, and edition CI failures
- *(audit)* type runtime audit emitter actions
- *(audit)* align action taxonomy with the semantic audit contract
- *(agent-ssh-runtime)* restore UpdateHooks dropped in surface rename
- *(agent-ssh-runtime)* restore UpdateHooks capability dropped during extraction
- preserve embedded ssh yield parity
- *(infra)* address verify-pass findings in agent-skills-a-infra
- *(agent-core)* silence RouterOsHostRuntime::executor() noise on cross-OS hosts
- *(clippy)* remediate new lint violations (panic, silent-failure, unsafe)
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

- update Cargo.toml dependencies
- *(surfaces)* migrate all InteractionDescriptor struct literals to new() constructor
- *(surfaces)* migrate SurfaceNode::Section literals to constructors; R1+R4-Rust fixes
- release
- *(agent-ssh)* remove EciesKeypair workaround; unify persist_tenant_id
- *(pki)* migrate service-sdk, cli, and integration-test keygen helpers to P-384
- release
- *(release-plz)* unblock PR creation via git_only baseline
- *(workspace)* rename uptrakit-internal-wire to uptrakit-wire
- *(release)* per-binary releases and publish hygiene
- rename surface runtime capability internals
- isolate plugin boundaries in track a
- extract ssh agent runtime
- *(agent-core)* public functions accept Arc<dyn HostRuntime> instead of Arc<dyn CommandExecutor>
- *(agent-core)* update.rs accepts Arc<dyn HostRuntime> instead of Arc<dyn CommandExecutor>
- *(agent-core)* version_check accepts Arc<dyn HostRuntime> instead of Arc<dyn CommandExecutor>
- *(agent-core)* update module doc comment to reflect resumable post-hook scheduling
- Implement Track C semantic boundary gate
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

## [0.0.3](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-ssh-v0.0.2...uptrakit-agent-ssh-v0.0.3) - 2026-05-18

### Added

- *(agent-ssh-runtime)* move db entities, migrations, and SSH logic modules from agent-ssh
- *(agent-ssh)* select RouterOsHostRuntime or StandardHostRuntime per host in client.rs
- *(agent-ssh)* auto-detect RouterOS in bootstrap_connect; route to RouterOS bootstrap
- *(agent-ssh)* add RouterOS bootstrap plan + execute (bootstrap_routeros.rs)
- *(agent-ssh)* add collect_remote_host_info_routeros and machine-ID extraction helpers
- *(agent-ssh)* add routeros_host_config SeaORM entity
- *(agent-ssh)* add routeros_host_config migration
- *(agent-ssh)* add RouterOsSshExecutor with typed RouterOS CLI methods
- *(agent-ssh)* add SFTP sftp_put/sftp_remove to SshSession and SshCommandExecutor
- *(plugins)* gate instance-scoped plugin construction by snapshot
- *(agent-ssh-runtime)* override service_migrations() on AgentSshHandler; remove transitional free fn
- *(agent-ssh-runtime)* add crypto helpers, AgentSshHandler, AgentSshMode, EciesKeypair, service_migrations()
- *(agent-ssh-runtime)* expand deps for incoming module migration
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
- *(agent-ssh)* commit missing routeros_host_config entity and migration files
- *(routeros)* wire host-info sync, VersionUnavailable on missing latest-version, fix stale doc
- *(verify)* address standards violations found in /verify pass
- *(audit-v2)* add correlation_id: None to existing AuditEventPayload literals
- *(web-api)* use SSH target for remote host display name
- *(agent-ssh-runtime)* report architecture and os_version for RouterOS hosts
- *(agent-ssh-runtime)* make RouterOS bootstrap actually configure the host
- *(agent-ssh-runtime)* support RouterOS SSH bootstrap
- *(agent-ssh-runtime,controller-runtime)* replace allow(unused_mut) with proper idioms
- *(agent-ssh-runtime)* add #[non_exhaustive] to AgentSshMode and SshAgentEvent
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

- *(agent-ssh)* remove EciesKeypair workaround; unify persist_tenant_id
- *(crypto)* [**breaking**] remove UPTRAKIT_MASTER_KEY env var; require --master-key-file
- *(agent-ssh)* remove orphaned commands/ directory
- *(agent-ssh)* thin to binary shell, delegate all logic to runtime
- *(agent-ssh)* migrate SshAgentHandler to dyn ServiceTransport
- *(agent-core)* public functions accept Arc<dyn HostRuntime> instead of Arc<dyn CommandExecutor>
- *(agent-ssh)* split SshCommandExecutor into base + PosixSshCommandExecutor
- *(pki)* migrate service-sdk, cli, and integration-test keygen helpers to P-384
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

## [0.0.2](https://github.com/worried-networking/uptrakit/compare/uptrakit-agent-ssh-v0.0.1...uptrakit-agent-ssh-v0.0.2) - 2026-05-05

### Added

- *(agent-ssh)* apply icons to SSH host actions and forward to interactions
- *(surfaces)* add icon field to InteractionDescriptor and validate it
- *(agent)* early result channel for resumable updates; try_recv drain in Completed handler
- *(wire)* add resumable to UpdateResultPayload, not_ready to VersionCheckResult
- *(agent-core)* PipelineResult, move post-hooks out of pipeline, resumable branch in execute_update
- *(task-18)* wire UptrakitSelfUpdatePlugin into controller-standalone registry
- *(plugins)* update all UpdateExecutor impls to return ExecuteUpdateResult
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

- add #[non_exhaustive] to interaction enums; add @container/buttons to workflow trigger
- *(clippy)* convert remaining cfg_attr allow → expect and fix unfulfilled expectations
- *(clippy)* convert all remaining #[allow] to #[expect] with reason
- *(clippy)* remediate new lint violations (panic, silent-failure, unsafe)
- *(agent)* early payload to_version=None; early_sent comments; SSH forwarder error break
- *(release-plz)* pin explicit versions, drop workspace.package.version, silence debug logs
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

- enable used_underscore_binding + used_underscore_items workspace-wide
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

## [0.0.1](https://github.com/worried-networking/uptrakit/releases/tag/uptrakit-agent-ssh-v0.0.1) - 2026-04-27

### Added

- *(shared-types)* introduce Severity enum for security impact
- *(surfaces)* add entity-link cell type, SurfaceEntityType, SurfaceEntityRef
- *(surfaces)* add #[non_exhaustive] to public surface enums + wildcard arms
- *(proxmox)* recreate PVE API token and config on host sync
- *(audit)* emit semantic mutation audit events
- port service providers and cli to surface runtime
- add agent-side host feature probing and expose in REST API
- *(agent)* handle config test requests on local and SSH agents
- *(controller)* add embedded SSH agent support
- *(agent-ssh)* add commands preview to planned actions
- *(agent-ssh)* convert bootstrap/sync to wizard actions with connect/execute steps
- *(display-version)* surface human-readable version labels from plugins
- *(agent-ssh)* add managed user to docker group on bootstrap/sync
- *(hosts)* sort hosts by lower(name) ascending by default
- *(db)* add functional indexes for lower(name) host sorting
- *(bootstrap)* detect FQDN for Proxmox guest bootstrap
- *(bootstrap)* make host name optional in standard SSH bootstrap action
- *(reset-data)* add backend for tenant data reset endpoint
- *(infra-core)* add #[non_exhaustive] to public plugin structs with constructors
- *(agent-ssh)* advertise InteractiveUpdates and handle UpdateStdinData
- make `interactive` a default feature in binary crates
- *(routes)* update all route handlers to use granular permission extractors
- propagate zeroconf feature to service binaries
- *(agent-core)* add interactive update execution support
- *(agent-ssh)* add interactive SSH command execution with PTY
- *(service-sdk)* add send_auto_paginate for transparent pagination
- *(extension-framework)* add batch_action flag to ActionDef
- *(agent-ssh)* migrate SSH pool and snapshot diff to use UUID keys
- *(agent-ssh)* add DB-level pagination to host listing
- *(sudoers)* add args_suffix to SudoCommandEntry for subcommand restrictions
- *(agent-ssh)* multi-guest parallel bootstrap for 'Bootstrap Discovered Guest'
- *(agent-ssh)* defer Proxmox auto-match until after ReportHosts
- *(wire)* add agent_host_id to HostInfo; controller uses it as hosts.id
- *(bootstrap-proxmox)* support stale SSH key removal in guest bootstrap
- *(proxmox)* add detect_pve_cluster_nodes helper
- *(agent-ssh)* load persisted tenant_id for CLI commands
- *(agent-ssh)* add auth override to sync-host UI extension action
- *(agent-ssh,proxmox)* PVE node matching by (pve_node_name, plugin_config_id)
- *(agent-ssh)* replace `update-sudoers` with `sync` command
- *(agent-ssh)* add pve_node_name column to ssh_hosts
- *(extension-framework)* add destructive action confirmation dialog
- *(agent-ssh)* add bootstrap-proxmox-guest action with auto-matching
- *(agent-ssh)* use `visible_when` for bootstrap form auth fields
- *(agent-ssh)* PVE cluster deduplication and tenant-scoped credentials
- *(agent-ssh)* add Proxmox guest bootstrap action and ReportPluginConfig response handling
- *(agent-ssh,web-api)* add PVE detection during bootstrap and ReportPluginConfig controller handler
- *(agent-ssh)* implement host bootstrap UI extension
- *(db,sdk)* add service_app_name to enrollment and DB entities
- *(security)* add remote freeze via SetUpdateFreeze wire message (ATK-17 Phase 3)
- *(security)* add agent-side update rate limiting (ATK-17 Phase 2)
- *(db)* add data_encryption_keys migration and entity
- *(controller)* add gated v1-to-v2 re-encryption pass
- *(agent)* add operator freeze file to halt update execution
- *(wire)* add batch host package update messages and version check routing fields
- add UpdateCategory enum, wire protocol field, and plugin interface
- *(command)* add env var support to CommandSpec
- *(agent-ssh)* auto-remove same-service keys on host bootstrap
- *(agent-ssh)* parallelize startup host info collection across hosts
- *(agent-ssh)* implement StdioTunnel over russh channels
- *(agent-ssh)* enable parallel updates across different hosts
- *(agent-ssh)* implement dynamic SSH host reload via snapshot polling
- *(agent-ssh)* add build_reload_host_infos and report_hosts_after_config_change
- *(agent-ssh)* add HostSnapshot and list_host_snapshots for change detection
- *(agent-ssh)* accept SSH address in update-sudoers command
- *(agent-ssh)* embed host UUID in authorized_keys comment
- *(agent-ssh)* implement SSH connection pool with idle TTL
- *(sudoers)* add SudoHelperScript for argument-validated sudo commands
- *(agent-ssh)* service ID comment and stale key detection in authorized_keys
- *(agent-ssh)* add --remove-stale-keys flag to bootstrap
- *(agent-ssh)* wrap executors with SudoAwareCommandExecutor and add CLI options
- *(agent-ssh)* add sudoers command module and update-sudoers subcommand
- *(db/agent-ssh)* add sudo tracking columns to ssh_hosts
- *(agent-core)* add ConnectionContext for SSH Docker host injection
- *(agent,agent-ssh,mqtt)* handle ServerRestarting with graceful disconnect
- *(logging)* add verbosity flags and structured log instrumentation
- *(autodiscovery)* implement software autodiscovery feature
- *(agent-ssh)* implement version check and update execution over SSH
- *(agent-ssh)* report enrolled SSH hosts to controller on connect
- *(agent-ssh)* accept positional SSH target in bootstrap command
- *(agent-ssh)* root-aware target username default and hardened user creation
- *(agent-ssh)* add SshCommandExecutor for remote command execution
- *(agent-ssh)* add SSH agent support and dual-mode password to bootstrap
- *(agent-ssh)* add host bootstrap subcommand
- *(agent-ssh)* add CLI host management subcommands
- add SSH-backed agent skeleton with controller enrollment and local encrypted storage

### Fixed

- *(agent-ssh)* collapse nested if into let-chain guard
- migrate SurfaceDescriptor struct literals to builder across all external crates
- make all pre-push quality gates pass
- *(ci)* resolve all backend-lint, frontend, semantic-boundary, markdown, and edition CI failures
- *(services)* make surface registration best effort
- make plugin surface API the real public boundary
- *(agent-ssh)* detect restricted sudoers with sudo -l
- *(tracing)* enable info logging for all uptrakit crates by default
- update capability count and fix ssh agent visibility after rebase
- *(wire)* restore generic Register message for capability negotiation on first connect
- *(wire)* remove obsolete Register sends from agent, agent-ssh, scheduler
- *(security)* wrap SSH credentials in SecretString in BootstrapParams
- replace #[cfg(not(feature))] with additive feature patterns
- address clippy warnings from complexity refactoring
- *(agent-ssh)* re-send UpdateStarted on reconnect for in-flight updates
- *(agent-ssh)* use raw SQL in drop-is_pve_node migration
- *(proxmox)* write pct/qm sudoers entries during host bootstrap
- *(proxmox)* remove dead is_pve_node check in run_proxmox_bootstrap
- *(agent-ssh)* replace println! with structured tracing in bootstrap
- *(agent-ssh)* render sudoers command specs safely
- *(agent)* delay initial host reports until settings arrive
- stop event loop from blocking on recv when service events are pending
- *(agent-ssh)* fix PTY exit-status race, output backpressure deadlock, and forwarder silent break
- *(wire)* add Other(String) catch-all to UpdateFinalStatus and DisconnectReason, Other{raw} to HookCommand for rolling-upgrade safety
- *(agent-ssh)* fix InFlightUpdate destructuring and test compatibility
- *(crypto)* convert DataKeyRing::new panic to Result
- *(agent)* run long operations in background to prevent WS write timeouts
- *(agent-ssh)* update remaining client tests to use uuid::Uuid
- *(agent-ssh)* run plugin migrations at startup
- *(agent-ssh)* enable russh default features to support RSA private keys
- *(agent-ssh)* run plugin compat probes against PVE guest, not PVE host
- *(agent-ssh)* spawn pending Proxmox match drain as background task
- *(bootstrap)* never remove non-uptrakit-owned keys from authorized_keys
- *(bootstrap-proxmox)* never remove non-uptrakit-owned keys from authorized_keys
- *(agent-ssh)* tighten PVE sudoers to specific subcommands only
- *(proxmox)* use full paths + sudo for pct/qm; add to sudoers on PVE sync
- *(agent-ssh)* reconcile pve_plugin_config_id in extension sync path
- *(agent-ssh)* fall back to node-name-only PVE host match on config mismatch
- *(agent-ssh)* drop executors before `disconnect_shared` to avoid Arc warning
- *(proxmox,agent-ssh)* fix approve-match, conditional row actions, guest bootstrap UX
- *(wire)* remove duplicate FieldDef builder methods after rebase
- *(agent-ssh)* surface bootstrap-proxmox in extension primary_actions
- *(agent-ssh)* use correct plugin type `infrastructure_proxmox` in ReportPluginConfig
- *(agent-ssh)* fix bootstrap failing with Unknown server key when fingerprint field left empty
- *(agent-ssh)* use Permission enum instead of raw strings in extension manifest
- *(agent-ssh,service-sdk)* defer ExtensionRegister until after capability negotiation
- *(agent-ssh)* spawn background tasks for check/discovery/batch ops
- *(agent)* emit warning and randomise unknown machine-ID fallback
- migrate all call sites to ColumnAadEntry, fix managed_ca_rotation test
- *(agent-ssh)* handle ExecuteBatchHostPackageUpdate with freeze check (ATK-17)
- *(agent-core)* send UpdateResult via send() to prevent silent drop
- *(command,agent-ssh)* add needs_setenv field; apply SETENV: only where needed
- *(command,agent-ssh)* use SETENV: + inline sudo env var forwarding
- *(agent-ssh)* close SSH channel stdin and honour spec.timeout
- remove unapproved .expect() uses and Report::new() violations
- *(agent-ssh)* fix TOCTOU race in SSH connection pool acquire
- *(agent-ssh)* run migrations at startup and ensure machine_id nullable
- *(agent-ssh)* change machine_id to Option<String>
- *(agent-ssh)* graceful sudoers when no commands resolve; suppress compat check warnings
- *(agent-ssh)* write SSH key in uptrakit/ subdir to avoid EPERM on temp dir
- *(agent-ssh)* filter sudoers by host compatibility before installing helpers
- *(agent-ssh)* change ssh_host timestamps from i64 to OffsetDateTime
- *(agent-ssh)* stop update_host_machine_id from bumping updated_at
- *(agent-ssh)* enable plaintext mode when --allow-plaintext-secrets has no master key
- *(agent-ssh)* persist agent user's sudo state, not override user's
- *(agent-ssh)* log stderr on remote command failure for diagnostics
- *(agent-ssh)* enforce strict host key checking in update-sudoers
- *(agent-ssh)* use SSH URL username when connecting in update-sudoers
- *(agent-ssh)* use sudo -n -l for bootstrap verification
- *(agent-ssh)* replace expect() on local_db with propagated LoopError
- *(command)* replace unimplemented!() with typed error for unknown HookShell
- frontend accessibility, security, and UX improvements with expanded tests
- resolve top 5 codereview issues across frontend, CLI, and SSH agent
- resolve top 5 codereview issues across codebase
- resolve top 5 codereview issues across codebase
- resolve top 5 code review findings across mqtt, agent-ssh, web-api-types, shared-types, and command
- resolve top 5 code review findings across directories, openapi-client, CLI, web-api-types, and shared-db
- resolve top 5 code review findings across 8 crates
- eliminate .expect() calls and improve error chain preservation
- resolve top 5 code review findings across 8 crates
- resolve top 5 code review findings across 8 crates
- resolve top 5 code review findings across 8 crates
- resolve top 5 code review findings across 8 crates
- *(controller)* resolve rebase and fix reverse-proxy test AppState init
- *(agent-ssh)* capture exit code from SSH commands
- *(agent-ssh)* use rsa-sha2-512/256 for RSA key authentication
- *(agent-ssh)* ensure state directory exists before use
- *(agent-ssh)* resolve clippy lints in ssh transport tests

### Other

- *(db)* enable WAL mode and busy-timeout for SQLite
- *(agent-infra)* type guest and proxy error contracts
- *(agent-ssh)* split surface runtime registration
- *(runtime-support)* extract ssh runtime flows and reuse batch helpers
- require labels for surface interactions
- *(deps)* bump russh 0.57 → 0.60
- *(surfaces)* remove extension-era runtime leftovers
- route ssh agent through registry boundary
- make infra invoker responses surface-native
- narrow ssh legacy response bridge
- build ssh surface registration directly
- make infra fallback surface-native
- make ssh actions surface-native
- rename surface runtime capability internals
- collapse agent ssh extension framework edge
- remove wire extension compat imports
- Implement Track C semantic boundary gate
- isolate plugin boundaries in track a
- extract ssh agent runtime
- migrate security_audit message prefixes to target: "security_audit"
- migrate all binaries to TracingBuilder
- *(service-sdk)* document SDK dispatch boundary and silence handler catch-all logs
- migrate all call sites to catalog/descriptor model
- *(types)* add foundation types for plugin framework redesign
- *(codereview)* update core runtime binary review findings
- *(agent-ssh)* extract library crate and generalize transport
- *(codereview)* refresh Rust backend review files
- *(plugin-core)* replace instance extension_manifests/extension_actions with static variants
- *(wire,sdk)* remove UpdateCapabilities in favour of Register
- *(wire)* unify Register message across all services; all services declare capabilities on connect
- *(agent-ssh)* decompose sync::run into focused helper functions
- extract shared infra plugin report helper in agent-ssh extension.rs
- remove fixed entries from CODEREVIEW.md files
- extract helpers to reduce cyclomatic complexity (fixes 2,4,5)
- *(plugins)* replace "requires root" phrasing in sudoers explanations
- extract helpers from ws handler loop and bootstrap connect
- update all references to removed host bootstrap/sync CLI commands
- *(agent-ssh)* split bootstrap/sync operations into connect/execute phases
- *(agent-ssh)* rename commands/ to operations/, remove CLI bootstrap/sync
- *(codereview)* extend backend review — 14-dimension analysis (2026-03-15)
- *(agent-ssh)* extract helpers from on_message and handle_host_config_changed
- *(ssh)* deduplicate stdout/stderr handling in drive_interactive_ssh_session
- *(agent-ssh)* extract bootstrap phases into helpers
- *(agent-ssh)* remove allow(unreachable_pub) via pub module chain
- *(core)* tighten pub to pub(crate) in binary crates
- Merge branch 'worktree-refactor/plugin'
- *(agent-ssh)* add sudoers unit tests for args_suffix and multi-entry
- *(plugins)* change args_suffix type to Cow<'static, str>
- update interactive feature documentation for default-on
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- *(codereview)* add 2026-03-10 comprehensive review across all 12 dimensions
- *(service-sdk)* remove tracing-subscriber, move init_tracing to binaries
- *(agent-ssh)* extract make_ssh_update_error_response helper
- *(agent-ssh)* add tenant isolation comment to host list functions
- update plugins, agents, scheduler for unified tracking
- *(wire)* fix event loop starvation, unify Duration types, split wire lib.rs into modules
- remove fixed issues from CODEREVIEW.md files
- *(agent-ssh)* extract shared run_remote method from execute/execute_quiet
- change AgentInfraPlugin trait host_id from &str to uuid::Uuid
- *(agent-ssh)* fix pre-existing rustfmt formatting
- *(agent-ssh)* genericize via AgentInfraRegistry, remove proxmox dep
- *(command)* promote build_remote_command_string to public API
- *(agent-ssh)* unify CLI and extension PVE sync into shared inner fn
- Revert "fix(agent-ssh): fall back to node-name-only PVE host match on config mismatch"
- *(agent-ssh)* rewrite extension manifest with type-safe builders
- merge 2026-03-06 parallel review findings into CODEREVIEW.md files
- *(agent-ssh)* add RemoteExecutor adapters, PVE DB columns, and refactor sudoers to use trait
- *(agent-ssh)* add tracing instrumentation for SSH operations
- *(agent-ssh)* send actions via ExtensionActionsRegister
- add descriptions to binary crates and remove mqtt publish=false
- fmt
- fmt
- *(agent-ssh)* DEK support; remove --upgrade-encryption
- update all callers to 2-arg encrypt_str/decrypt_str/EncryptedString::new
- *(db)* replace raw SQL in agent-ssh migrations with sea_query builders
- eliminate raw SQL from tests and migrations
- fix top-5 code-review issues and repair reencrypt tests
- *(codereview)* update backend code review findings
- migrate external deps to workspace = true
- *(codereview)* add tests, consistency, maintainability, and database dimensions to all per-crate reviews
- *(codereview)* remove fixed issues, update summaries
- *(codereview)* remove already-fixed and false-positive items
- *(agent-ssh)* make SshConnectionPool cheaply cloneable
- *(codereview)* remove fixed issues from all CODEREVIEW.md files
- remove fixed issues from CODEREVIEW.md files
- document non_exhaustive, HTTP timeouts, and parking_lot; clarify start_paused rule
- *(agent-core)* simplify ConnectionContext after StdioTunnel
- *(codereview)* comprehensive backend code review across 6 dimensions
- apply cargo fmt to all changed files
- *(service-sdk)* deduplicate resolve_shutdown and init_tracing
- *(agent-ssh)* add hostname context to SSH log events
- apply cargo fmt and prettier formatting
- apply rustfmt after rebasing onto main
- fix AGENTS.md crate layout, update dev docs, and clean up CODEREVIEW files
- *(cargo)* add workspace lints and consolidate inline dependencies
- apply cargo fmt across workspace
- *(plugins)* rename crate packages to encode category
- *(deps)* promote plugin-core, plugin-registry, and command to workspace deps
- *(services)* remove SERVICE_TYPE constant from all service binaries
- update documentation for plugin architecture
- *(wire)* rename provider_type/provider_config to plugin_type/plugin_config
- rename providers to plugins throughout the codebase
- *(service-sdk)* remove init_tracing; move subscriber init to binaries
- *(crypto)* gate sea-orm impls behind optional feature
- apply cargo fmt to entire workspace
- *(deps)* sync sea-orm-migration pins to rc.34
- add comprehensive code review findings
- add comprehensive code review findings
- *(wire)* replace protocol_version with capability-based negotiation
- remove obsolete TESTCOV files
- *(codereview)* resolve all remaining open code review findings
- *(docker-registry)* pull images via bollard and restore SshCommandExecutor
- remove upstream crate tests, add AsyncAPI spec conformance
- apply cargo fmt formatting across workspace
- convert LoopError from struct to thiserror enum with Report<T>
- simplify ServiceHandler trait with #[async_trait]
- consolidate service event loops into SDK-managed callbacks
- refresh TESTCOV.md with cargo-llvm-cov coverage data after rebase
- add unit tests for next 10 uncovered critical paths
- add test coverage analysis (TESTCOV.md) for 16 crates
- cargo fmt + fix clippy await_holding_lock in shared-db test
- update CODEREVIEW files and documentation for resolved issues
- consolidate UpdateOutputStream into OutputStreamType and remove ShellType alias
- extract crypto module into standalone uptrakit-crypto crate
- add CODEREVIEW.md for wire, service-sdk, agent, mqtt, agent-ssh crates
- add extensibility-focused code review findings
- *(deps)* replace workspace-wide tokio full with per-crate minimal features
- apply rustfmt after rebase
- *(types)* use Uuid instead of String for all entity ID fields
- replace Result<T, String> with typed error enums across codebase
- *(wire)* replace close reason string constants with CloseReason enum
- cargo fmt

### Security

- *(crypto)* clear UPTRAKIT_MASTER_KEY env var after reading (ATK-03)
- *(crypto)* EncryptedString::new requires master key, no plaintext fallback
