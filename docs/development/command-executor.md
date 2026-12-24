# Command Executor

The `CommandExecutor` trait decouples plugin logic from the command execution transport. Plugins build a
`CommandSpec` describing _what_ to run, and the injected executor decides _how_ to run it (locally, over SSH, etc.).

**Related docs:**

- [Plugin Guidelines](plugin-guidelines.md) -- plugin architecture and construction
- [Coding Standards](coding-standards.md) -- error handling conventions used throughout
- [SSH Agent Architecture](../architecture/ssh-agent.md) -- future SSH executor use case
- [Secure Development](../security/secure-development.md) -- shell injection prevention

## Key types

Core data types (`CommandSpec`, `CommandMode`, `CommandOutput`, `InteractiveHandle`) live in
`crates/shared/command/src/types.rs`. The `CommandExecutor` trait and its implementations live in
`crates/shared/command/src/executor.rs`. All are re-exported from `uptrakit_command` and
`uptrakit_plugin_infrastructure_core::command`.

### `CommandSpec`

Describes a command to execute without specifying the transport.

```rust
pub struct CommandSpec {
    pub mode: CommandMode,
    pub working_dir: Option<String>,
    pub timeout: Option<std::time::Duration>,
    pub privileged: bool,
    pub envs: Vec<(String, String)>,
    pub abandonment: AbandonmentPolicy,
}
```

Convenience constructors:

| Constructor                               | Description                                                                                                                                             |
| ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CommandSpec::exec(program, args)`        | Direct program execution (no shell).                                                                                                                    |
| `CommandSpec::shell(command)`             | Shell command via Bash with fail-early settings (`set -euo pipefail`).                                                                                  |
| `CommandSpec::shell_with(command, shell)` | Shell command with a specific shell (`Bash`, `Sh`).                                                                                                     |
| `.with_working_dir(dir)`                  | Builder method to set the working directory.                                                                                                            |
| `.privileged()`                           | Mark the command as requiring elevated privileges (used with `SudoAwareCommandExecutor`).                                                               |
| `.with_timeout(duration)`                 | Set a maximum execution time; on expiry the executor kills the command and returns a deadline error (see [Deadline outcomes](#deadline-outcomes)).      |
| `.with_env(name, value)`                  | Add an environment variable (local: set on the process; SSH: `NAME='VALUE'` prefix; sudo: `NAME=VALUE` between `sudo -n` and `--`, requires `SETENV:`). |
| `.drain_on_abandon()`                     | Set `abandonment` to `AbandonmentPolicy::DrainOnAbandon` (see below).                                                                                   |

#### Command deadline and abandonment

Every execution path is bounded by a deadline. When `spec.timeout` is `None`,
the executor resolves `DEFAULT_COMMAND_TIMEOUT` (600s) **at the execution
decision point** inside `run_command_exec_impl`. The default is never written
back into the `CommandSpec` itself. So callers that inspect the spec after
dispatch (promotion, update-budget forwarding) still observe `timeout: None`.
They can substitute their own budget before execution. At 80% of the resolved
budget a structured `tracing::warn!` fires. A command that completes above 80%
of its budget is logged again with its program, duration and budget
(`warn_slow_command`). The SSH executor logs only this second line. At the
deadline the executor kills the command's whole process group (see [Kill
escalation](#kill-escalation)) and returns a deadline error.

A command is complete when its leader has exited and its output pipes are
closed. A background child that inherits the pipes keeps the command open, so
the deadline covers it too. Redirect the output of a process that must outlive
its command.

`abandonment: AbandonmentPolicy` governs what happens if the execution future itself is dropped
before completion (e.g. the caller's task is cancelled) — orthogonal to the timeout above:

- `AbandonmentPolicy::CloseOnAbandon` (default): `kill_on_drop(true)` is set on
  the spawned child and a `GroupKillGuard` is armed at spawn. Dropping the
  future (an outer cancellation) SIGKILLs the command's process group, not only
  the leader that `kill_on_drop` reaches. Root-owned members of the group (a
  `sudo` child) survive when the agent is unprivileged. Correct for read-only
  commands (version checks, detection) where a half-finished side effect is
  harmless.
- `AbandonmentPolicy::DrainOnAbandon` (via `.drain_on_abandon()`): the child is
  left to run to completion in the background (`kill_on_drop` is off and the
  guard is not armed at spawn). A detached `ReaderAbandonGuard` drains its
  stdout/stderr pipes, so it never blocks on a full pipe. One full command
  budget, measured from the moment of abandonment, bounds the drain. Used for
  update commands. They mutate host state and a dropped task must not interrupt
  them mid-flight.

The policy does not change deadline expiry. The budget is the hard bound under
both policies. A `DrainOnAbandon` command that reaches its own deadline is
killed like any other. The policy decides only what happens to the output
readers on the way out. When the future ends (deadline or external
cancellation), `ReaderAbandonGuard`'s drop aborts the readers for
`CloseOnAbandon` and drains them for `DrainOnAbandon`. The deadline path never
aborts readers on the strength of the group probe. The probe is diagnostic only.
It cannot prove that nobody holds the pipes. This records a deviation from the
original milestone wording, which aborted both readers unconditionally on a
timeout.

#### Kill escalation

`run_command_exec_impl` (`crates/shared/command/src/command.rs`) spawns every
non-interactive command into its own process group. It uses `process_group(0)`,
the safe std/tokio API, with no `unsafe` `pre_exec`. So a kill reaches pipeline
members and grandchildren and not only the direct child. The interactive (PTY)
path already starts its own session with `setsid()` in `pre_exec`. The
escalation lives in `crates/shared/command/src/signals.rs`
(`terminate_group_with_escalation`):

1. SIGTERM to the group. On Linux, `EPERM` means that every remaining member is
   owned by another user. The root child of `sudo` is an example. macOS also
   answers `EPERM` while the group holds only exited members that nobody has
   reaped yet. So the escalation waits one poll interval (50 ms), and the leader
   must exit in that time. Then it probes the group once. An empty group is
   dead. In every other case the kill is reported as failed. No SIGKILL is sent
   after an `EPERM`.
2. Wait up to `KILL_GRACE` (10 s) for the leader and every other member to
   exit. A shell leader dies on SIGTERM at once, while the package manager it
   started can still need time to roll back. The wait ends early when no live
   member is left.
3. SIGKILL to the group, **always**. A member that ignores SIGTERM must not
   outlive the deadline.
4. Wait up to `KILL_REAP_GRACE` (5 s) for the leader to be reaped and for the
   group to be empty. On Linux a group signal counts as delivered when any
   member received it. So a mixed group (agent-owned plus root-owned members,
   for example a Shell-mode script that runs `sudo`) passes steps 1 and 3
   without `EPERM`. Only this empty-group check catches it. The kill is then
   reported as failed.

A leader can exit before the deadline while a member of its group keeps the
output open. The deadline path then reaps the leader.
`terminate_leaderless_group` does the same steps without it. If the group has no
live member, no signal is sent and the command ends with `TimedOut`.

The kill scope is the leader and its process group. A process that left the
group is outside it, for example a daemon that called `setsid`. Such a process
gets no signal. It can still hold the output of the command after the deadline,
but it does not change the result.

The group-empty check is a signal-0 probe plus a procfs scan (`GroupProbe`:
`Empty`, `Present`, `OnlyZombies`). On Linux, zombie members count as killed.
The shipped image runs the controller (and its embedded agent) as PID 1 without
an init (`docker/Dockerfile` `ENTRYPOINT`). Killed members are re-parented to a
PID 1 that never reaps them. They stay zombies until the container stops. Under
such a PID 1 a timeout returns up to `KILL_REAP_GRACE` later. A `hidepid` procfs
mount hides root-owned members from the scan. Signal-0 can succeed only because
agent-owned zombies remain in the group. Then a hidden root-owned survivor is
not seen and the group counts as killed. Once no agent-owned member is left,
signal-0 fails with `EPERM` and the survivor is reported. On macOS there is no
procfs and the check relies on signal-0 alone. So a member that exited and is
never reaped counts there as a survivor.

`GroupKillGuard` (`signals.rs`) is held from spawn to completion. The guard is
armed at spawn for `CloseOnAbandon` specs. It is armed for every spec once the
deadline fires. So a cancellation during the escalation still ends in the group
SIGKILL. The guard is disarmed when the command completes and after the
escalation. A later signal could hit a reused process group or a background
process that the command started on purpose. A `DrainOnAbandon` command
cancelled from outside before its deadline is abandoned passively and keeps
running.

While the command runs, a signal of the armed guard must not hit another process
group. So the executor reads the output to its end first and reaps the leader
last. An exited leader that is not reaped keeps the group id in use, also when
every other member has exited. `LocalRemoteExecutor` uses the same order. The
kill escalation reaps the leader earlier. Then the remaining members keep the
group id in use. The final SIGKILL can follow the exit of the last member by up
to one poll interval (50 ms). This remainder is accepted.

A command started from a foreground terminal (development, `cargo run`, a
manually started agent) is no longer in the terminal's foreground process group
because of `process_group(0)`. Ctrl-C does not reach it. A child that opens
`/dev/tty` (a host-key or password prompt) is stopped by SIGTTIN/SIGTTOU until
the deadline kill. This is harmless under a systemd unit. When Ctrl-C ends the
parent (for example a manual `agent bootstrap-host`), no deadline remains. The
running command then continues until it exits on its own.

#### Deadline outcomes

A command that does not finish normally ends in one of these `CommandError`
variants. The enum is `#[non_exhaustive]` and lives in
`crates/shared/command/src/error.rs`.

| Variant              | Meaning                                                                                                                                                                                                                                |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `TimedOut`           | The deadline fired and the command is dead: leader reaped and group empty (or zombies only), or, remotely, the wrapper ended it. Interactive SSH always reports this variant (see below). Retryable.                                   |
| `KilledBySignal(n)`  | The command died from a signal the executor did not send (an OOM kill, an external SIGTERM). `n` is the raw signal number; `0` means the signal is unknown. Retryable.                                                                 |
| `TimedOutUnkillable` | The deadline fired and the leader or a member of its process group survived the escalation, or the group could not be signalled. The process may still hold resources: not retryable. A process that left the group does not cause it. |

`deadline_error(reaped)` in `signals.rs` maps the escalation result to the first
or third variant on both the non-interactive and the interactive local arm.
`uptrakit-plugin-infrastructure-core` maps `KilledBySignal` and
`TimedOutUnkillable` to the matching `PluginError` variants explicitly.
`PluginError::is_retryable()` is `true` for `TimedOut` and `KilledBySignal`. It
is `false` for `TimedOutUnkillable`. A retry would stack a second run on a
process that may still hold a package-manager lock. `0` (signal unknown) appears
when the local path could not read the number or an SSH signal name has no local
mapping.

#### Update budget and the outer wraps

An update command (`BudgetForwardingExecutor` and
`ForwardingInteractiveExecutor`, `crates/shared/agent-core/src/update.rs`) runs
under one absolute deadline per update or batch. The deadline is
`payload.timeout` counted from the moment the deadline is taken, which is before
version detection. `budget_runtime_for_update` takes it when it builds the
`BudgetForwardingExecutor`. `execute_update_interactive` takes it for the
`ForwardingInteractiveExecutor`. Each command without a plugin-set timeout
receives the time remaining. A plugin-set timeout wins. A command that would
start with less than `MIN_UPDATE_COMMAND_BUDGET` (30 s) remaining is not
started. `apply_update_budget` returns `CommandError::TimedOut` and the update
fails with a timeout. A mutating command killed seconds after it began can leave
a package database wedged.

The outer update-pipeline wraps (`execute_update` in `update.rs`, the batch path
in `client.rs`) run `outer_wrap_duration(budget)`. This is the budget plus
`UPDATE_KILL_ALLOWANCE` (30 s = `KILL_GRACE` + `KILL_REAP_GRACE` + 15 s). The
command's own deadline therefore fires first. Its escalation completes before an
outer wrap could drop the pipeline future. `HOOK_TIMEOUT` (300 s) bounds
lifecycle hooks separately. It fires before a hook command's own 600 s default
deadline. The cancelled hook is a `CloseOnAbandon` command. So on the local
agent `GroupKillGuard` SIGKILLs its process group. The unprivileged agent cannot
signal the root-owned members of that group (the `sudo` child of a privileged
hook). On an SSH host the agent sends no such signal. See [Per-hook plugin
timeout](../security/secure-development.md#per-hook-plugin-timeout).

#### The `privileged` flag

Set `privileged: true` on a `CommandSpec` when the command requires root or elevated privileges to
execute (for example, running `apt-get install`). Do **not** hardcode `sudo` in the command program
or arguments — use `.privileged()` instead:

```rust
// ✓ Correct: declare privilege intent, let the executor handle sudo
CommandSpec::exec("apt-get", ["install", "-y", "package"]).privileged()

// ✗ Wrong: hardcoding sudo prevents executor-level control
CommandSpec::exec("sudo", ["apt-get", "install", "-y", "package"])
```

The `.privileged()` flag has no effect on `Shell` mode specs — shell commands control their own
privilege escalation. If `.privileged()` is set on a `Shell` spec, a warning is logged and the spec
is passed through unchanged.

### `CommandMode`

```rust
pub enum CommandMode {
    Exec { program: String, args: Vec<String> },
    Shell { command: String, shell: HookShell },
}
```

- **Exec**: runs the program directly without a shell (arguments are not interpreted).
- **Shell**: wraps the command in fail-early settings and invokes through the selected shell.

### `CommandOutput`

```rust
pub struct CommandOutput {
    pub output: String,
    pub exit_code: i32,
}
```

### `CommandExecutor` trait

```rust
#[async_trait]
pub trait CommandExecutor: Send + Sync {
    async fn execute(
        &self,
        spec: &CommandSpec,
        output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> Result<CommandOutput>;

    async fn execute_quiet(&self, spec: &CommandSpec) -> Result<CommandOutput>;
}
```

- `execute()` streams output lines through `output_tx` for real-time progress reporting.
- `execute_quiet()` accumulates output silently (no streaming channel needed).

Both return `Result<CommandOutput>` -- errors are raised when the process fails to spawn or exits with a non-zero code.

When compiled with the `interactive` feature, the trait gains two additional methods:

- `execute_interactive()` -- allocates a PTY and returns an `InteractiveHandle` for bidirectional I/O.
- `supports_interactive()` -- returns `true` if the executor supports interactive execution.

See [Interactive Updates Development](interactive-updates.md) for details on the `InteractiveHandle`
type and the PTY implementation.

### `LocalCommandExecutor`

The default implementation. Delegates to `tokio::process::Command` on the local machine.

```rust
pub struct LocalCommandExecutor;
```

No configuration needed — instantiate with `LocalCommandExecutor` and wrap in `Arc`:

```rust
let executor: Arc<dyn CommandExecutor> = Arc::new(LocalCommandExecutor);
```

### `SudoAwareCommandExecutor`

A decorator executor that conditionally prepends `sudo` for `privileged` specs based on the runtime host context.

```rust
pub struct SudoAwareCommandExecutor {
    inner: Arc<dyn CommandExecutor>,
    context: SudoContext,
}
```

#### `SudoContext`

Controls whether and how `sudo` is prepended:

```rust
pub struct SudoContext {
    pub is_root: bool,          // agent user is UID 0
    pub sudo_available: bool,   // passwordless sudo is available
    pub policy: SudoPolicy,
}
```

`SudoPolicy` (default: `Auto`) determines the behavior:

| Variant        | String            | Behavior                                                    |
| -------------- | ----------------- | ----------------------------------------------------------- |
| `Auto`         | `"auto"`          | Prepend `sudo` when not root AND `sudo_available` is `true` |
| `ForceWith`    | `"force_with"`    | Always prepend `sudo` (unless root)                         |
| `ForceWithout` | `"force_without"` | Never prepend `sudo`                                        |

`SudoContext::default()` encodes the backward-compatible assumption used by the local agent:
non-root user, sudo available, auto policy. This matches the old hardcoded-sudo behavior.

#### How it works

`SudoAwareCommandExecutor::apply_sudo()` inspects each spec before delegating to the inner executor:

1. If `!spec.privileged` or `!context.should_use_sudo()` — passes the spec through unchanged.
2. If `spec.privileged && context.should_use_sudo()` and mode is `Exec { program, args }`:
   - Rewrites the program to `sudo` and puts `-n` (see below), the
     `NAME=VALUE…` assignments, `--` and the old program before the old
     arguments. `execute` and `execute_quiet` thus run
     `sudo -n NAME=VALUE… -- PROG ARGS…`, and `execute_interactive` runs
     `sudo NAME=VALUE… -- PROG ARGS…`.
   - `-n` is added only on the non-interactive paths (`execute`,
     `execute_quiet`), so sudo fails fast instead of prompting into a pipe.
     `execute_interactive` omits `-n` so sudo can prompt on the PTY.
   - Any `envs` on the spec are forwarded as inline `NAME=VALUE` assignments
     **before** the `--` marker (e.g.
     `sudo -n DEBIAN_FRONTEND=noninteractive -- apt-get update -q`). They MUST
     precede `--`: after it, sudo takes the first `NAME=VALUE` as the command.
     Sudo parses these natively when the sudoers entry carries `SETENV:`, which
     Uptrakit-generated entries include when the plugin sets `needs_setenv`. The
     `envs` field is cleared on the resulting spec to avoid double-setting.
   - `--` ends option parsing, so a dash-leading program name is never parsed as
     a sudo option.
   - Using `env VAR=val PROG` is intentionally avoided: it would cause sudo to authorise `/usr/bin/env`
     rather than the actual program, breaking the `NOPASSWD: SETENV: /path/to/PROG` sudoers match.
3. If mode is `Shell { .. }` — emits `tracing::warn!` and passes through unchanged (shell commands handle their own privilege).

#### Usage

```rust
use std::sync::Arc;
use uptrakit_command::{
    CommandExecutor, LocalCommandExecutor,
    SudoAwareCommandExecutor, SudoContext,
};

// Local agent: use default context (backward-compatible sudo behavior)
let raw: Arc<dyn CommandExecutor> = Arc::new(LocalCommandExecutor);
let executor: Arc<dyn CommandExecutor> =
    Arc::new(SudoAwareCommandExecutor::new(raw, SudoContext::default()));

// SSH agent: load context from database
let executor: Arc<dyn CommandExecutor> =
    Arc::new(SudoAwareCommandExecutor::new(raw, host.resolved_sudo_context()));
```

The SSH agent stores `is_root`, `sudo_available`, and `sudo_policy` in the `ssh_hosts` table and
reads them back via `Model::resolved_sudo_context()`. When the values are unknown (`NULL`) in the
database, `resolved_sudo_context()` defaults to `sudo_available = true` for backward compatibility
with hosts bootstrapped before the sudo tracking migration.

See [SSH Agent Architecture — Sudo Context](../architecture/ssh-agent.md#sudo-context-and-dynamic-execution) for the full SSH agent integration.
See [Sudoers Management](../security/sudoers-management.md) for the security model and operator guidance.

## Plugin construction

Every plugin struct stores `Arc<dyn CommandExecutor>` and receives it via the constructor:

```rust
pub struct MyPlugin {
    config: MyConfig,
    executor: Arc<dyn CommandExecutor>,
}

impl MyPlugin {
    pub fn new(config: MyConfig, executor: Arc<dyn CommandExecutor>) -> Self {
        Self { config, executor }
    }
}
```

The `PluginCatalog` creates plugins via the descriptor's role creation functions, forwarding the executor to each plugin:

```rust
let desc = PluginCatalog::get_descriptor(plugin_ids::RELEASES_GITHUB)?;
let plugin = (desc.roles.update_executor.create)(&config, executor.clone())?;
```

## Using the executor in plugins

### Streaming execution (e.g., `execute_update`)

```rust
let cmd_output = self
    .executor
    .execute(&CommandSpec::shell(&install_cmd), output_tx)
    .await
    .context_transform(|e| PluginError::InstallFailed(e.to_string()))?;
```

### Quiet execution (e.g., `detect_installed_version`)

```rust
let cmd_output = self
    .executor
    .execute_quiet(&CommandSpec::exec("brew", ["info".to_string(), "--json=v2".to_string(), name.to_string()]))
    .await?;
```

### Direct exec vs shell

Use `CommandSpec::exec()` when running a known program with fixed arguments (avoids shell
interpretation). Use `CommandSpec::shell()` when the command requires shell features (pipes, variable
expansion, compound statements).

## `PosixSshCommandExecutor`

The SSH-backed implementation lives in
`crates/core/agent-ssh-runtime/src/ssh_executor.rs`. It runs commands on remote
hosts via an `SshSession` from the SSH transport layer.

In practice, `PosixSshCommandExecutor` is always wrapped with
`SudoAwareCommandExecutor` in the SSH agent's handler functions — never used
bare:

```rust
use std::sync::Arc;
use uptrakit_command::{CommandExecutor, SudoAwareCommandExecutor};

// Wrap an authenticated SSH session in Arc and pass it to the executor.
let session = Arc::new(session);
let raw: Arc<dyn CommandExecutor> = Arc::new(PosixSshCommandExecutor::new(Arc::clone(&session)));
// Wrap with sudo-aware behavior from the database-backed context.
let executor: Arc<dyn CommandExecutor> =
    Arc::new(SudoAwareCommandExecutor::new(raw, host.resolved_sudo_context()));

// Use exactly like LocalCommandExecutor — plugins are transport-agnostic.
let output = executor
    .execute_quiet(&CommandSpec::exec("uname", ["-r".to_string()]))
    .await?;
```

### How it works

1. `CommandSpec::resolve()` converts the spec to `(program, args)` regardless of mode. Shell mode
   specs are resolved to `(shell_executable, ["-c", wrapped_command])`.
2. `build_remote_command_string_wrapped()` shell-escapes every component with
   `shell_escape()` and joins them into a single command string. When
   `working_dir` is set, it prepends `cd '<dir>' &&`. When a
   `RemoteTimeoutWrapper` is passed, `timeout -k <KILL_GRACE> <budget>` is
   inserted between the env assignments and the program (see [Remote deadline
   wrapper](#remote-deadline-wrapper)).
3. The command string is passed to
   `SshSession::exec_command_streaming_outcome()`, which runs it on the remote
   host and optionally streams output lines through an
   `mpsc::Sender<UpdateOutputLine>`. The outcome carries the exit code and, when
   the remote ended by a signal without an exit status, the signal name.
4. Transport errors map to `CommandError::CommandSpawn` and non-zero exit codes
   map to `CommandError::CommandFailed`, matching `LocalCommandExecutor`
   semantics. A signal death without exit status maps to `KilledBySignal(n)`
   (`n` from the SSH signal name, `0` for an unknown name). A deadline maps as
   described below.

The executor lives in `crates/core/agent-ssh-runtime/src/ssh_executor.rs`
(`PosixSshCommandExecutor`).

### Remote deadline wrapper

The remote side has no process group the agent can signal. So a plain SSH
command that hits its local deadline would keep running on the host. A non-PTY
session gets no SIGHUP when the channel closes. For eligible commands
`run_remote_on` therefore prefixes the program with GNU `timeout -k`:

- **Per-session behavioural probe.** `SshSession::timeout_wrapper_path()` probes
  once per session (cached in `TimeoutProbeCache`,
  `crates/core/agent-ssh-runtime/src/ssh_transport.rs`): `command -v timeout`,
  then `timeout -k 1 1 true` must exit 0, then `timeout -k 1 0.2 sleep 5` must
  exit 124. BusyBox below 1.30 and toybox reject `-k`. BusyBox 1.30 and later
  reports expiry as 143. Both fail closed: no wrapper. A failed probe, or a
  probe command that exceeds `TIMEOUT_PROBE_STEP_BUDGET` (10 s each), disables
  the wrapper for the session.
- **Pinned absolute path.** The wrapper uses the path `command -v` reported (one
  absolute path, no control characters), shell-escaped, never a bare `timeout`.
- **Eligibility** (`wrapper_eligible`). Privileged specs are never wrapped, also
  when the agent runs as root and no `sudo` rewrite happens. A spec whose
  resolved program is `sudo` is never wrapped. `SudoAwareCommandExecutor`
  already rewrote such a spec. A spec that cannot be resolved is never wrapped
  either. Wrapping `sudo` would kill only the unprivileged front-end. The
  sudoers `TIMEOUT=` backstop (see [Sudoers
  Management](../security/sudoers-management.md)) covers the root side of
  selected commands. A Shell-mode spec whose command string calls `sudo` itself
  is still eligible. The wrapper then bounds the shell, not the root child.
- **Exit mapping** (`outcome_into_result`). Exit codes 124 and 137 and a remote
  exit-signal `KILL` map to `TimedOut` only when the wrapper was applied to this
  execution. Otherwise a program's own 124 stays `CommandFailed(124)`.
- **Local deadline** (`local_deadline_error`). The local SSH deadline maps to
  `TimedOut` when the wrapper was applied. It maps to the non-retryable
  `TimedOutUnkillable` when it was not, because the unwrapped remote process
  keeps running.
- **Known gap.** The remote budget starts after the local one and rounds up to
  whole seconds. So a wrapped remote process can live up to about `KILL_GRACE` +
  1 s after the local `TimedOut`. A version-check retry (backoff from 5 s,
  `run_with_retry` in `crates/shared/agent-core/src/version_check.rs`) can
  briefly overlap it. This is accepted: version checks are read-only, and update
  commands are never retried (`run_with_retry` is called only from the
  version-check path in `uptrakit-agent-core`).
- **Interactive SSH is not wrapped.**

### Interactive SSH deadline

When an interactive SSH session reaches its budget, `terminate_on_deadline`
(`crates/core/agent-ssh-runtime/src/ssh_transport.rs`) sends `\x03` through the
PTY and drains output for up to `INTERACTIVE_SIGINT_GRACE` (5 s). Only if the
drain did not end does it send the SSH `signal KILL`. It then flushes pending
output and returns `CommandError::TimedOut`. The result is always `TimedOut`,
also when the remote exited during the drain. Closing the channel makes sshd
hang up the PTY. The kernel then sends SIGHUP to the session without a
permission check. sshd sends the SSH `KILL` as the login user. So for a
privileged (sudo) session only that PTY hangup reaches the root processes. The
local interactive (PTY) path uses `KILL_REAP_GRACE` for its bounded reap and the
group-empty check, then `deadline_error`. Its deadline also covers a child that
keeps running after the PTY output has ended.

### Output limits

Both `PosixSshCommandExecutor` and `LocalCommandExecutor` enforce a 10 MB output
limit to prevent OOM from runaway commands.

## StdioTunnel

The `StdioTunnel` trait (`crates/shared/command/src/executor.rs`) provides bidirectional byte-stream
tunnelling through a `CommandExecutor`. It enables plugins to communicate with remote processes over
raw stdin/stdout channels rather than line-oriented command output.

```rust
pub trait StdioTunnel: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}
```

Two opt-in methods on `CommandExecutor` expose the capability:

| Method                       | Default                              | Description                            |
| ---------------------------- | ------------------------------------ | -------------------------------------- |
| `supports_stdio_tunnel()`    | `false`                              | Whether this executor can open tunnels |
| `open_stdio_tunnel(command)` | Returns `UnsupportedOperation` error | Open a tunnel to the given command     |

Every decorator executor forwards both methods to its inner executor. See
[Writing a decorator executor](#writing-a-decorator-executor).
`SudoAwareCommandExecutor` forwards them unchanged. Tunnels are raw byte
streams that bypass sudo wrapping.

### `SshStdioTunnel`

`PosixSshCommandExecutor` (`crates/core/agent-ssh-runtime/src/ssh_executor.rs`)
implements `supports_stdio_tunnel()` returning `true` and opens tunnels via
`SshSession::open_channel_for_command()`. The returned `SshStdioTunnel`
(`crates/core/agent-ssh-runtime/src/ssh_stdio_tunnel.rs`) wraps a
`russh::ChannelStream` and implements `AsyncRead + AsyncWrite` by delegating
through pin projection.

### Docker socket proxy

The Docker plugin uses `StdioTunnel` to proxy Docker API traffic over an SSH connection without
spawning a second SSH session. When `executor.supports_stdio_tunnel()` returns `true` and no explicit
`docker_host` is configured, `DockerSocketProxy` (`crates/plugins/releases/docker/src/docker_proxy.rs`)
starts a local Unix socket that bridges each accepted connection to `docker system dial-stdio` via the
tunnel. Bollard then connects to this local socket using its `unix://` codepath.

See [Docker Plugin — Remote Docker via SSH](../end-user/plugins/docker.md#remote-docker-via-ssh) for
end-user details.

## Implementing additional executors

To run commands over a different transport, implement the `CommandExecutor` trait:

```rust
#[async_trait]
impl CommandExecutor for MyExecutor {
    async fn execute(
        &self,
        spec: &CommandSpec,
        output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> Result<CommandOutput> {
        let (program, args) = spec.resolve();
        // Run the command via your transport, stream output through output_tx
        todo!()
    }

    async fn execute_quiet(&self, spec: &CommandSpec) -> Result<CommandOutput> {
        let (program, args) = spec.resolve();
        // Run the command, accumulate output
        todo!()
    }
}
```

### Writing a decorator executor

A decorator executor wraps an inner `CommandExecutor` and changes some calls
on the way through. Examples:

- `SudoAwareCommandExecutor` (`crates/shared/command/src/sudo.rs`) adds
  `sudo`.
- `BudgetForwardingExecutor` (`crates/shared/agent-core/src/update.rs`)
  applies the update budget.
- `ForwardingInteractiveExecutor` (same file) promotes the update command to
  a PTY.

A decorator must override every `CommandExecutor` method that has a default
body. It forwards each one to the inner executor, also the methods that it
does not change. These methods are `supports_stdio_tunnel`,
`open_stdio_tunnel` and, under the `interactive` feature,
`supports_interactive` and `execute_interactive`. A method left to the trait
default returns `false` or `UnsupportedOperation`. It then hides the
capability of the inner executor.

`BudgetForwardingExecutor` once had this defect. It dropped the stdio
tunnel. GitHub-release updates on SSH hosts then failed with "stdio
tunnel not supported by this executor". Docker updates on SSH hosts lost
their `docker system dial-stdio` tunnel and connected to the Docker daemon of
the agent host instead.

The trait keeps its default bodies on purpose. Leaf executors, most of them
test doubles, need only the two required methods. The `interactive` pair must
keep its defaults. A leaf crate cannot see the features of `uptrakit-command`.
So workspace feature unification can enable `interactive` there and add
methods that the leaf lacks. The tunnel pair is not feature-gated. It keeps
its defaults to spare every leaf executor and test double a body. A required
method would still not force a decorator to forward it.

The tests of every decorator call the shared conformance check. It comes
from the `test-support` feature of `uptrakit-command`. Add this line to
`[dev-dependencies]`:

```toml
uptrakit-command = { workspace = true, features = ["test-support"] }
```

Then call the check and assert an empty result:

```rust
#[tokio::test]
async fn my_decorator_forwards_all_capabilities() {
    let gaps = uptrakit_command::test_support::forwarding_gaps(|inner| {
        Arc::new(MyDecorator { inner }) as Arc<dyn CommandExecutor>
    })
    .await;
    assert!(gaps.is_empty(), "MyDecorator drops capabilities: {gaps:?}");
}
```

`forwarding_gaps` wraps a probe that has every capability, and also a
`NoopCommandExecutor`. It returns one `ForwardingGap` for each defaulted
method that did not reach the inner executor. It also flags a decorator that
claims a capability that its inner executor does not have.

When you add a defaulted method to `CommandExecutor`, add a `ForwardingGap`
variant and a check for it in `forwarding_gaps`. Then forward the method in
every decorator.

## Testing

In tests, use `LocalCommandExecutor` wrapped in `Arc`:

```rust
fn test_executor() -> Arc<dyn CommandExecutor> {
    Arc::new(LocalCommandExecutor)
}

#[test]
fn create_plugin() {
    let plugin = MyPlugin::new(config, test_executor());
    // ...
}
```

For unit tests that should not execute real commands, implement a mock executor:

```rust
struct MockExecutor {
    output: String,
    exit_code: i32,
}

#[async_trait]
impl CommandExecutor for MockExecutor {
    async fn execute(
        &self,
        _spec: &CommandSpec,
        _output_tx: &mpsc::Sender<UpdateOutputLine>,
    ) -> Result<CommandOutput> {
        Ok(CommandOutput {
            output: self.output.clone(),
            exit_code: self.exit_code,
        })
    }

    async fn execute_quiet(&self, _spec: &CommandSpec) -> Result<CommandOutput> {
        Ok(CommandOutput {
            output: self.output.clone(),
            exit_code: self.exit_code,
        })
    }
}
```

For a test that needs a tunnel-capable executor, use
`CapabilityProbeExecutor` from `uptrakit_command::test_support` (feature
`test-support`). It records each spec of `execute` and `execute_quiet`, and
each command of `open_stdio_tunnel`. Each tunnel is an in-memory
`tokio::io::duplex` pair. `take_tunnel_peer()` returns the other half, so the
test can read the uploaded bytes. Keep payloads below
`PROBE_TUNNEL_BUFFER_BYTES`, or read the peer concurrently.
