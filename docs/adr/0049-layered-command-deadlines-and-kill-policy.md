# 0049 — Layered command deadlines and kill policy

Date: 2026-12-21

## Status

Accepted

## Context

A command that hangs on a host used to hang the operation that started it, and
nothing bounded the damage:

- **No default deadline.** Before `DEFAULT_COMMAND_TIMEOUT` (600 s) was resolved
  inside the executor, a `CommandSpec` without an explicit timeout ran
  unbounded.
- **Single-process kills.** The first deadline path only SIGKILLed the direct
  child (`kill_on_drop`, then `child.start_kill()`). Pipeline members and
  grandchildren of `sh -c`, which is how package managers run, kept running and
  kept holding package-manager locks.
- **Signals collapsed to an exit code.** A child that died from a signal
  surfaced as exit `-1` (`status.code().unwrap_or(-1)`). That was
  indistinguishable from a failure. The same code reported a timed-out child
  that could not be killed like one that could.
- **No independent bound on the remote or root side.** Over SSH the local
  deadline closes the channel, but a non-PTY remote process gets no SIGHUP and
  keeps running. A root process started through `sudo` is beyond the
  unprivileged agent's reach altogether.

## Decision

Three layers bound a command. Each layer works when the one above it has failed.

1. **Report deadline** (in-function). The deadline is enforced inside the
   executor function with `select!`/`sleep_until` (and, for SSH, inside the
   stream loop). An outer `tokio::time::timeout` around an executor body is not
   the mechanism: cancelling the future from outside cannot run a graceful kill.
2. **Kill escalation.** Locally, the command runs in its own process group. For
   a non-interactive command the deadline sends SIGTERM to the group. It then
   waits up to `KILL_GRACE` (10 s) for every member to exit, not only for the
   leader. Then it sends SIGKILL to the group. It waits up to
   `KILL_REAP_GRACE` (5 s) for the leader to be reaped and the group to be
   empty. The interactive (PTY) deadline arm sends the group SIGKILL at once.
   It sends no SIGTERM and waits no `KILL_GRACE`. Then it does the same bounded
   reap and group-empty check. The local provisioning executor
   (`LocalRemoteExecutor`, for example in `agent bootstrap-host`) also sends the
   group SIGKILL at once. It does no reap or group-empty check, and it always
   reports `CommandError::TimedOut`. Remotely, a probed `timeout -k` wrapper
   does the same on the host.
3. **Root backstop.** Refresh-class sudoers entries carry a `TIMEOUT=` limit
   that the host's sudo enforces even when the agent is gone. It is
   version-gated (sudo 1.8.20 or later) and fires only when layers 1 and 2
   failed.

### Defaults are resolved at the execution decision point

`DEFAULT_COMMAND_TIMEOUT` is applied where the command is executed. It is never
written back into the `CommandSpec`. So callers that inspect the spec afterwards
(promotion, update-budget forwarding) still see `timeout: None`. They can
substitute their own budget.

### The exit taxonomy distinguishes three outcomes

`CommandError::TimedOut` means the deadline fired and the command is dead.
`CommandError::KilledBySignal(n)` means a signal the executor did not send ended
the command (`0` = signal unknown). `CommandError::TimedOutUnkillable` means the
deadline fired and the leader or a member of its process group survived the
escalation, or the group could not be signalled. Only the third is not
retryable (`PluginError::is_retryable()`), because a retry would stack a second
run on a process that may still hold a lock. `CommandError` is
`#[non_exhaustive]` and the plugin layer maps the new variants explicitly.

The kill scope is the leader and its process group. A process that left the
group is outside the kill scope and does not change the result. This is
also true when it still holds the output of the command. The executor does not
infer a survivor from open output pipes. A reader that has not seen the end of a
pipe yet looks the same as a reader that waits for such a process.

### ADR-0024's reaper extends to per-row budgets and `Pending` rows

[ADR-0024](0024-update-liveness-and-interrupted-status.md) defines the terminal
states and a reaper for `InProgress` rows with one fixed budget. This decision
extends that reaper in two ways.

- **Per-row budgets.** Each `update_history` row records its budget in
  `timeout_seconds`, set at creation, and the reaper reads it
  (`update_reaper.rs`). The command's own deadline and escalation end a hung
  update at that budget. So the reaper's `started_at + timeout + grace` rule
  describes real agent behaviour.
- **`Pending` rows.** A `Pending` row older than `PENDING_DISPATCH_GRACE`
  (600 s) is reaped to `Interrupted`, because nothing shows that its dispatch
  started. The reaper does this only when no live service linked to the host is
  connected or was seen within that grace. This does not prove that the agent
  never got the dispatch. The remaining overlap is stated in
  [Update History](../architecture/update-history-entity.md).

ADR-0024 forbids a reaper that keys on connectivity, because an `InProgress` row
can have a live session behind a network partition. That rule stays in force for
`InProgress` rows. Nothing runs for a `Pending` row. So its age is the trigger,
and the absence of the service is only an added precondition. Mechanics live in
[update-history-entity.md](../architecture/update-history-entity.md#pending-row-reaping).

### A safe `process_group(0)` spawn replaces `pre_exec(setsid)`

The design called for `pre_exec(setsid)` on the non-interactive path. That needs
`unsafe`, which AGENTS.md bans, and `process_group(0)` gives the same
pgid-equals-pid group through a safe API. The interactive (PTY) path keeps its
existing `setsid()` in `pre_exec`, which it needs for the controlling terminal.
This is a recorded deviation from the design.

### Further recorded deviations from the design (M2)

The landed code differs from the design in six more points.

- **Field name.** The design names `command_timeout` and
  `with_command_timeout()` on `SudoCommandEntry`. The code uses `root_backstop`
  and `with_root_backstop()`. The name states what the limit is: the layer 3
  backstop.
- **Value.** The design gives about 730 s, "rounded to 900 s". The code uses
  `SUDO_REFRESH_BACKSTOP` = 730 s without rounding: the 600 s default, the 10 s
  `KILL_GRACE` and 120 s of slack. The constant derives by name from the
  executor constants, so it follows them when they change.
- **Installer.** The design asks to update the PVE helper-script installer to
  emit `TIMEOUT=` lines behind the version check. The installer
  (`scripts/pvehs/install/uptrakit-install.sh`) has no sudoers copy of its own
  any more. It runs `agent bootstrap-host`, which probes `sudo -V` and renders
  the same `TIMEOUT=` lines. The requirement is met through `bootstrap-host`.
- **Self-verification trigger.** The design asks for the check "at startup (and
  on sudoers-relevant config change)". The code runs it on every connect, that
  is at agent start and at every reconnect. The declared entries come from the
  compiled-in plugin catalog, so they change only with a new binary, and a new
  binary restarts the agent. A sudoers file rewritten while the agent stays
  connected is reported at the next reconnect.
- **Cargo feature.** The design turns `interactive = ["rustix"]` into
  `interactive = []`. The code sets `interactive` to the five features
  `rustix/pty`, `rustix/termios`, `rustix/stdio`, `rustix/alloc` and
  `rustix/std`. `rustix` is now a non-optional dependency with only the
  `process` feature. The PTY code needs the other `rustix` features. The feature
  names no optional dependency. That was the goal of the design.
- **Interactive ladder order.** The design makes channel close the primary step
  and the SSH `signal` request a fallback. The code sends `\x03`, drains for
  `INTERACTIVE_SIGINT_GRACE`, and sends `signal KILL` only when the drain did
  not end. It then closes the channel explicitly, because a dropped
  `russh::Channel` sends nothing to the server.

### Readers follow the abandonment policy, not the kill result

The design (M2.1) aborted both output reader tasks on a timeout. That would hand
a still-running mutating process an `EPIPE` whenever the kill failed. The landed
behaviour: the deadline arm does not touch the readers. When the future ends,
`ReaderAbandonGuard`'s drop decides by `AbandonmentPolicy`: `CloseOnAbandon`
aborts them. `DrainOnAbandon` drains them within one command budget and then
aborts. `CloseOnAbandon` does not wait for EOF. The drop aborts both readers as
soon as the deadline arm bails. So output not yet read from the pipes is
discarded. Only `DrainOnAbandon` keeps draining (bounded by one command budget).
The group probe behind the kill result is diagnostic only and never gates a
reader abort. This settles the design's "aborts both reader tasks" wording as an
owner-approved amendment.

### Update commands share one deadline

An update (or a batch) has one absolute deadline, `payload.timeout` counted from
the moment the budget wrapper is built, before version detection. Each command
without a plugin-set timeout gets the time remaining. The outer update-pipeline
wraps run `payload.timeout` plus `UPDATE_KILL_ALLOWANCE` (30 s = `KILL_GRACE` +
`KILL_REAP_GRACE` + 15 s). So the command's own deadline and its escalation end
a hung update. The outer wrap does not drop the future.

### Remote wrapper, interactive ladder and sudo hardening

The remote `timeout -k` wrapper is applied only after a per-session behavioural
probe, with a pinned absolute path, and never to privileged or `sudo` commands.
Exit 124 and 137 and a remote exit-signal `KILL` map to `TimedOut` only when the
wrapper was applied. The interactive SSH deadline sends `\x03` and drains for
`INTERACTIVE_SIGINT_GRACE` (5 s). It sends an SSH `signal KILL` only if the
drain did not end. It then closes the channel. Managed non-interactive sudo
calls render `sudo -n NAME=VALUE… -- PROG ARGS…`. A connect-time check compares
`sudo -n -l` with the declared entries and records the `sudoers_drift` host
feature. Mechanics live in
[command-executor.md](../development/command-executor.md) and
[sudoers-management.md](../security/sudoers-management.md).

## Consequences

- **Unkillable processes are surfaced, not hidden.** A timed-out command that
  survives the escalation, including a root-owned member of a mixed group
  (agent-owned plus `sudo` children), is reported as `TimedOutUnkillable`. Linux
  reports a group signal as delivered when any member received it. So only the
  empty-group check after the SIGKILL catches the mixed group.
- **Zombie members count as killed, and PID 1 may never reap them.** The group
  check reads procfs so zombies count as dead. The shipped image runs the
  controller and its embedded agent as PID 1 without an init. So killed members
  stay zombies until the container stops. A timeout there returns up to
  `KILL_REAP_GRACE` (5 s) later.
- **A `hidepid` procfs mount hides root-owned survivors.** When signal-0
  succeeds only because of agent-owned zombies, a hidden root-owned survivor is
  not seen and counts as killed.
- **An update command is refused when too little budget remains.** A command
  with less than `MIN_UPDATE_COMMAND_BUDGET` (30 s) left is not started. The
  update fails with `TimedOut`. A mutating command killed seconds after it began
  can leave a package database wedged. That is worse than not starting it.
- **sudo-rs hosts have no layer 3.** Only Todd Miller's sudo at 1.8.20 or later
  gets `TIMEOUT=`. sudo-rs rejects it in `visudo`, so the probe never emits it
  there. Sudo older than 1.8.20 loses only layer 3.
- **The root backstop leaves grandchildren alive.** On sudo 1.9.13p3 the
  `TIMEOUT=` kill reaches only the direct command and exits 129. Its children
  survive as root under PID 1, also with `use_pty`. The backstop therefore stays
  scoped to shallow read-only and refresh commands, never to mutating or
  interactive entries.
- **A wrapped remote SSH process can outlive the local `TimedOut`.** The remote
  budget starts later and rounds up. So the process can live about `KILL_GRACE`
  plus 1 s past the local error. A version-check retry (backoff from 5 s) can
  briefly overlap it. That is acceptable. Version checks are read-only and
  update commands are never retried.
- **Wrapper absence degrades gracefully.** BusyBox and toybox `timeout` and
  macOS fail the probe closed: no wrapper, and a local SSH deadline then reports
  the non-retryable `TimedOutUnkillable`.
- **Commands started from a foreground terminal no longer receive the terminal's
  Ctrl-C.** `process_group(0)` leaves the terminal's foreground group. A child
  that opens `/dev/tty` is stopped by SIGTTIN/SIGTTOU until the deadline kill.
  Harmless under a systemd unit.
- **Interactive SSH sessions are not wrapped, and the SSH `KILL` only reaches
  the login user.** For a privileged (sudo) session the PTY hangup on channel
  close is the step that reaches the root processes.
- **Kill-path tests run in real time by documented exception.** They spawn real
  processes and cannot use a paused clock. See
  [Testing](../development/testing.md).
